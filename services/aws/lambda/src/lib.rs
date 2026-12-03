#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// Function lifecycle is generic CRUD; the resource policy (permissions), versions and the
/// `GetFunction` envelope are served here.
pub struct Lambda {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Lambda {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
    })
}

fn not_found(msg: String) -> CloudError {
    CloudError::not_found(msg).with_code("ResourceNotFoundException")
}

fn public(body: &Value) -> Value {
    let mut v = body.clone();
    if let Some(o) = v.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    v
}

impl Lambda {
    fn function(&self, ctx: &RequestContext, name_or_arn: &str) -> Result<CrudRecord, CloudError> {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        // Accepts a name, partial ARN or full ARN (`…:function:name[:qualifier]`).
        let name = name_or_arn
            .split(":function:")
            .nth(1)
            .map(|r| r.split(':').next().unwrap_or(r))
            .unwrap_or(name_or_arn);
        self.generic
            .engine()
            .get(
                &ctx.sandbox,
                "function",
                &format!("{account}/{region}/{name}"),
            )
            .ok_or_else(|| {
                not_found(format!(
                    "Function not found: arn:aws:lambda:{region}:{account}:function:{name}"
                ))
            })
    }

    fn policy_doc(rec: &CrudRecord) -> Option<Value> {
        let statements = rec.body["_policy"].as_array().filter(|a| !a.is_empty())?;
        Some(json!({"Version": "2012-10-17", "Id": "default", "Statement": statements}))
    }

    fn custom(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let rec = self.function(ctx, input.param("FunctionName").unwrap_or_default())?;
        let arn = rec.body["FunctionArn"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        Ok(match op {
            "AddPermission" => {
                let b = &input.body;
                let sid = b["StatementId"].as_str().unwrap_or_default().to_string();
                let mut statements = rec.body["_policy"].as_array().cloned().unwrap_or_default();
                if statements.iter().any(|s| s["Sid"] == sid.as_str()) {
                    return Err(CloudError::new(mcle_sdk::error::ErrorKind::Conflict, format!("The statement id ({sid}) provided already exists. Please provide a new statement id, or remove the existing statement."))
                        .with_code("ResourceConflictException"));
                }
                let principal = b["Principal"].as_str().unwrap_or("*");
                let principal = if principal.ends_with(".amazonaws.com") {
                    json!({"Service": principal})
                } else if principal == "*" {
                    json!("*")
                } else {
                    json!({"AWS": principal})
                };
                let mut statement = json!({"Sid": sid, "Effect": "Allow", "Principal": principal, "Action": b["Action"], "Resource": arn});
                let mut cond = serde_json::Map::new();
                if let Some(v) = b.get("SourceArn") {
                    cond.insert("ArnLike".into(), json!({"AWS:SourceArn": v}));
                }
                if let Some(v) = b.get("SourceAccount") {
                    cond.insert("StringEquals".into(), json!({"AWS:SourceAccount": v}));
                }
                if !cond.is_empty() {
                    statement["Condition"] = Value::Object(cond);
                }
                statements.push(statement.clone());
                let mut body = rec.body.clone();
                body["_policy"] = json!(statements);
                body["RevisionId"] = json!(self.host.ids.uuid().to_string());
                self.generic.engine().replace(&ctx.sandbox, rec, body)?;
                OpOutput::json_status(201, json!({ "Statement": statement.to_string() }))
            }
            "GetPolicy" => {
                let doc = Self::policy_doc(&rec).ok_or_else(|| {
                    not_found("The resource you requested does not exist.".into())
                })?;
                OpOutput::json(
                    json!({"Policy": doc.to_string(), "RevisionId": rec.body["RevisionId"]}),
                )
            }
            "RemovePermission" => {
                let sid = input.param("StatementId").unwrap_or_default();
                let mut statements = rec.body["_policy"].as_array().cloned().unwrap_or_default();
                let before = statements.len();
                statements.retain(|s| s["Sid"] != sid);
                if statements.len() == before {
                    return Err(not_found(format!(
                        "Statement {sid} is not found in resource policy."
                    )));
                }
                let mut body = rec.body.clone();
                body["_policy"] = json!(statements);
                self.generic.engine().replace(&ctx.sandbox, rec, body)?;
                OpOutput::empty(204)
            }
            "ListVersionsByFunction" => OpOutput::json(json!({ "Versions": [public(&rec.body)] })),
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Lambda {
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
        if meta.crud.is_none() {
            return self.custom(ctx, meta.name, &input);
        }
        let name = input.param("FunctionName").map(str::to_string);
        let mut out = self.generic.serve(ctx, meta, input).await?;
        if meta.name == "GetFunction" {
            if let (Body::Json(v), Some(name)) = (&mut out.body, name) {
                let rec = self.function(ctx, &name)?;
                v["Code"] = json!({"RepositoryType": "S3", "Location": format!("{}/lambda-code/{}", ctx.public_base_url, rec.name)});
                v["Tags"] = rec.body["_Tags"].clone();
            }
        }
        Ok(out)
    }
}
