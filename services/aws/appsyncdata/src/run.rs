//! Resolving one field: authorization, then the unit or pipeline resolver attached to it.

use crate::auth::{permits, Caller, Mode};
use crate::{Api, AppSyncData};
use mcle_cloud_aws::appsync as shared;
use mcle_engine_graphql::{Failure, FieldError, FieldRequest, Resolve, Schema};
use mcle_sdk::{CallTarget, CloudId, InternalCall, OpInput, RequestContext, Scope};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub(crate) struct Resolver<'a> {
    service: &'a AppSyncData,
    ctx: &'a RequestContext,
    api: &'a Api,
    schema: &'a Schema,
    headers: Value,
    caller: Caller,
    /// IAM answers by `Type.field`.
    allowed: BTreeMap<String, bool>,
    invoked: usize,
}

/// What running the code or data source of a field came to.
type Step = Result<Value, FieldError>;

fn failed(message: impl Into<String>) -> FieldError {
    FieldError::new(message, "Code")
}

fn raised(e: &Value) -> FieldError {
    FieldError {
        message: e["message"].as_str().unwrap_or_default().to_string(),
        error_type: e["errorType"].as_str().map(str::to_string),
        data: e["data"].clone(),
        error_info: e["errorInfo"].clone(),
    }
}

/// The state one resolver's handlers share.
struct Scratch {
    context: Value,
    errors: Vec<FieldError>,
}

impl<'a> Resolver<'a> {
    pub(crate) fn new(
        service: &'a AppSyncData,
        ctx: &'a RequestContext,
        api: &'a Api,
        schema: &'a Schema,
        input: &OpInput,
        caller: Caller,
    ) -> Self {
        let headers: Map<String, Value> = input
            .headers
            .iter()
            .filter(|(k, _)| k != "authorization" && !k.starts_with("x-mcle-"))
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        Resolver {
            service,
            ctx,
            api,
            schema,
            headers: Value::Object(headers),
            caller,
            allowed: BTreeMap::new(),
            invoked: 0,
        }
    }

    async fn authorized(&mut self, parent: &str, field: &str) -> bool {
        if !permits(self.schema, self.api, &self.caller, parent, field) {
            return false;
        }
        if self.caller.mode != Mode::Iam {
            return true;
        }
        let name = format!("{parent}.{field}");
        if let Some(a) = self.allowed.get(&name) {
            return *a;
        }
        let params = [
            ("apiId", self.api.id.as_str()),
            ("typeName", parent),
            ("fieldName", field),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let call = InternalCall {
            cloud: CloudId::AWS,
            target: CallTarget::Op {
                service: shared::DATA_SERVICE.into(),
                op: "AuthorizeField".into(),
                path_params: params.to_vec(),
            },
            sandbox: self.ctx.sandbox.clone(),
            principal: self.ctx.principal.clone(),
            scope: Scope::Aws {
                account: self.api.account.clone(),
                region: self.api.region.clone(),
            },
            query: Vec::new(),
            headers: Vec::new(),
            body: Value::Null,
            raw: Default::default(),
            origin: mcle_cloud_aws::targets::resource_id(self.api.arn()),
            depth: 1,
        };
        let allowed = match self.service.host.invoker() {
            Ok(invoker) => invoker.call(call).await.is_ok(),
            Err(_) => false,
        };
        self.allowed.insert(name, allowed);
        allowed
    }

    /// Runs one handler. The stash and appended errors carry over in `scratch`.
    async fn handler(
        &mut self,
        code: &str,
        phase: &str,
        scratch: &mut Scratch,
    ) -> Result<(Value, Option<String>), FieldError> {
        let answer = shared::run(&self.service.host, code, phase, &scratch.context)
            .await
            .map_err(|e| failed(e.0))?;
        for e in answer["errors"].as_array().into_iter().flatten() {
            scratch.errors.push(raised(e));
        }
        if let Some(errors) = answer["codeErrors"].as_array() {
            let all: Vec<&str> = errors.iter().filter_map(|e| e["value"].as_str()).collect();
            return Err(failed(all.join("; ")));
        }
        if let Some(why) = answer["failed"].as_str() {
            return Err(failed(why));
        }
        if !answer["error"].is_null() {
            return Err(raised(&answer["error"]));
        }
        if !answer["stash"].is_null() {
            scratch.context["stash"] = answer["stash"].clone();
        }
        let result = answer.get("result").cloned().unwrap_or(Value::Null);
        Ok((result, answer["early"].as_str().map(str::to_string)))
    }

    /// `request`, the data source, then `response`.
    async fn step(
        &mut self,
        code: &str,
        source: &str,
        scratch: &mut Scratch,
    ) -> Result<(Value, bool), FieldError> {
        scratch.context["result"] = Value::Null;
        scratch.context["error"] = Value::Null;
        let (request, early) = self.handler(code, "request", scratch).await?;
        if let Some(skip) = early {
            return Ok((request, skip == "END"));
        }
        match self
            .service
            .fetch(self.ctx, self.api, source, &request)
            .await
        {
            Ok(result) => scratch.context["result"] = result,
            Err(e) => {
                scratch.context["error"] = json!({"message": e.message, "type": e.error_type});
            }
        }
        let (result, early) = self.handler(code, "response", scratch).await?;
        Ok((result, early.as_deref() == Some("END")))
    }

    async fn pipeline(&mut self, resolver: &Value, scratch: &mut Scratch) -> Step {
        let code = resolver["code"].as_str().unwrap_or_default();
        let (before, early) = self.handler(code, "request", scratch).await?;
        scratch.context["prev"] = json!({ "result": before });
        if early.is_none() {
            let functions = resolver["pipelineConfig"]["functions"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for id in functions {
                let id = id.as_str().unwrap_or_default();
                let key = format!("{}/{id}", self.api.key);
                let function = self
                    .service
                    .records
                    .functions
                    .get(&self.ctx.sandbox, &key)
                    .ok_or_else(|| failed(format!("No function with id {id}.")))?;
                let (result, end) = self
                    .step(
                        function["code"].as_str().unwrap_or_default(),
                        function["dataSourceName"].as_str().unwrap_or_default(),
                        scratch,
                    )
                    .await?;
                scratch.context["prev"] = json!({ "result": result });
                if end {
                    break;
                }
            }
        }
        scratch.context["result"] = scratch.context["prev"]["result"].clone();
        scratch.context["error"] = Value::Null;
        Ok(self.handler(code, "response", scratch).await?.0)
    }

    async fn attached(&mut self, resolver: &Value, scratch: &mut Scratch) -> Step {
        if resolver["kind"] == "PIPELINE" {
            return self.pipeline(resolver, scratch).await;
        }
        let source = resolver["dataSourceName"].as_str().unwrap_or_default();
        match resolver["code"].as_str() {
            Some(code) => Ok(self.step(code, source, scratch).await?.0),
            // A direct Lambda resolver: the function receives the context.
            None => {
                let mut context = scratch.context.clone();
                context["arguments"] = context["args"].take();
                let request = json!({"operation": "Invoke", "payload": context});
                self.service
                    .fetch(self.ctx, self.api, source, &request)
                    .await
            }
        }
    }
}

#[async_trait::async_trait]
impl Resolve for Resolver<'_> {
    async fn resolve(&mut self, r: FieldRequest<'_>) -> Option<Failure> {
        let one = |error: FieldError| Failure {
            value: Value::Null,
            errors: vec![error],
        };
        let name = &r.field.name;
        let limit = self.api.record["queryDepthLimit"].as_u64().unwrap_or(0);
        if limit > 0 && r.depth as u64 > limit {
            return Some(one(FieldError::new(
                format!("Query depth limit of {limit} exceeded"),
                "QueryDepthLimitReached",
            )));
        }
        if !self.authorized(r.parent_type, name).await {
            return Some(one(FieldError::new(
                format!("Not Authorized to access {name} on type {}", r.parent_type),
                "Unauthorized",
            )));
        }
        let key = format!("{}/{}.{name}", self.api.key, r.parent_type);
        let resolver = self
            .service
            .records
            .resolvers
            .get(&self.ctx.sandbox, &key)?;
        self.invoked += 1;
        let limit = match self.api.record["resolverCountLimit"].as_u64() {
            Some(0) | None => 10_000,
            Some(n) => n,
        };
        if self.invoked as u64 > limit {
            return Some(one(FieldError::new(
                format!("Resolver count limit of {limit} exceeded"),
                "ResolverCountLimitReached",
            )));
        }
        let env = self
            .api
            .record
            .get("environmentVariables")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let mut scratch = Scratch {
            context: json!({
                "args": r.args,
                "identity": self.caller.identity,
                "source": r.source,
                "request": {"headers": self.headers, "domainName": null},
                "info": {
                    "fieldName": name,
                    "parentTypeName": r.parent_type,
                    "variables": r.variables,
                    "selectionSetList": r.selection_list,
                },
                "env": env,
                "stash": {},
                "prev": null,
                "result": null,
                "error": null,
                "outErrors": [],
            }),
            errors: Vec::new(),
        };
        let outcome = self.attached(&resolver, &mut scratch).await;
        let mut errors = scratch.errors;
        let value = match outcome {
            Ok(v) => v,
            Err(e) => {
                errors.push(e);
                Value::Null
            }
        };
        Some(Failure { value, errors })
    }
}
