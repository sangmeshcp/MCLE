//! Cloud Control API over the resource handlers that CloudFormation publishes.

#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod bucket;
mod call;
mod patch;
mod requests;
mod types;

use call::Api;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub fn facade(host: &Host, _: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(requests::CloudControl::new(host))
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidRequestException")
}

fn required<'a>(body: &'a Value, name: &str) -> Result<&'a str, CloudError> {
    body[name]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{name} is required")))
}

fn max_results(body: &Value) -> Result<usize, CloudError> {
    match &body["MaxResults"] {
        Value::Null => Ok(100),
        n => n
            .as_u64()
            .filter(|n| (1..=100).contains(n))
            .map(|n| n as usize)
            .ok_or_else(|| invalid("MaxResults must be between 1 and 100")),
    }
}

impl requests::CloudControl {
    async fn get(&self, api: &Api, body: &Value) -> Result<Value, CloudError> {
        let (name, ty) = requests::resource_type(body)?;
        let id = required(body, "Identifier")?;
        let found = types::read(api, ty, id)
            .await
            .map_err(requests::not_found(name, id))?;
        Ok(json!({
            "TypeName": name,
            "ResourceDescription": {"Identifier": id, "Properties": found.model().to_string()},
        }))
    }

    async fn list(&self, api: &Api, body: &Value) -> Result<Value, CloudError> {
        let (name, ty) = requests::resource_type(body)?;
        if !body["ResourceModel"].is_null() {
            return Err(invalid("MCLE does not filter by ResourceModel"));
        }
        let max = max_results(body)?;
        let after = body["NextToken"].as_str().unwrap_or_default();
        let mut ids = types::list(api, ty).await?;
        ids.sort();
        ids.retain(|id| id.as_str() > after);
        let mut out = Vec::new();
        let mut next = None;
        for id in ids {
            if out.len() == max {
                next = out
                    .last()
                    .and_then(|d: &Value| d["Identifier"].as_str().map(str::to_string));
                break;
            }
            match types::read(api, ty, &id).await {
                Ok(found) => {
                    out.push(json!({"Identifier": id, "Properties": found.model().to_string()}))
                }
                // Gone since it was listed, or not one Cloud Control shows.
                Err(e) if e.kind == mcle_sdk::error::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        let mut answer = json!({"TypeName": name, "ResourceDescriptions": out});
        if let Some(next) = next {
            answer["NextToken"] = json!(next);
        }
        Ok(answer)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for requests::CloudControl {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let body = &input.body;
        for refused in ["RoleArn", "TypeVersionId"] {
            if !body[refused].is_null() {
                return Err(invalid(format!("MCLE does not support {refused}")));
            }
        }
        let api = self.api(ctx);
        let out = match meta.name {
            "CreateResource" => self.create(&api, body)?,
            "UpdateResource" => self.update(&api, body)?,
            "DeleteResource" => self.delete(&api, body)?,
            "GetResource" => self.get(&api, body).await?,
            "ListResources" => self.list(&api, body).await?,
            "GetResourceRequestStatus" => self.status(&api, body)?,
            "ListResourceRequests" => self.history(&api, body)?,
            "CancelResourceRequest" => self.cancel(&api, body)?,
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        };
        Ok(OpOutput::json(out))
    }
}
