//! Function URLs: their configuration, and the resolvers the HTTP data plane invokes through.

use crate::{invalid, not_found, now_iso, parse_name, scope, Lambda};
use bytes::Bytes;
use mcle_runtime::Functions;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, CrudRecord, OpInput, OpOutput, RequestContext, Scope};
use serde_json::{json, Value};
use std::sync::Arc;

const NS: &str = "lambda-urls";

fn public(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    v
}

fn with_scope(ctx: &RequestContext, account: &str, region: &str) -> RequestContext {
    RequestContext {
        scope: Scope::Aws {
            account: account.to_string(),
            region: region.to_string(),
        },
        ..ctx.clone()
    }
}

impl Lambda {
    pub(crate) fn url_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        rec: &CrudRecord,
        q: Option<&str>,
    ) -> Result<OpOutput, CloudError> {
        let (account, region) = scope(ctx);
        let name = rec.body["FunctionName"].as_str().unwrap_or_default();
        let mut arn = rec.body["FunctionArn"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if let Some(q) = q {
            if q != "$LATEST" && !rec.body["_aliases"][q].is_object() {
                return Err(not_found(format!(
                    "The resource you requested does not exist. Alias not found: {arn}:{q}"
                )));
            }
            arn = format!("{arn}:{q}");
        }
        let key = format!("{account}/{region}/{name}/{}", q.unwrap_or(""));
        let sb = &ctx.sandbox;
        let b = &input.body;
        let existing = self.host.state.get(NS, sb, &key);
        let missing = || {
            not_found(format!("The resource you requested does not exist. (Function URL config not found for {arn})"))
        };
        let auth = |v: &Value| -> Result<(), CloudError> {
            match v.as_str() {
                None | Some("NONE" | "AWS_IAM") => Ok(()),
                Some(a) => Err(invalid(format!("1 validation error detected: Value '{a}' at 'authType' failed to satisfy constraint: Member must satisfy enum value set: [NONE, AWS_IAM]"))),
            }
        };
        Ok(match op {
            "CreateFunctionUrlConfig" => {
                if existing.is_some() {
                    return Err(CloudError::new(
                        ErrorKind::Conflict,
                        format!("Failed to create function url config for [functionArn = {arn}]. Error message:  FunctionUrlConfig exists for this Lambda function"),
                    )
                    .with_code("ResourceConflictException"));
                }
                if b["AuthType"].is_null() {
                    return Err(invalid("1 validation error detected: Value null at 'authType' failed to satisfy constraint: Member must not be null"));
                }
                auth(&b["AuthType"])?;
                let id = self.host.ids.alnum(32).to_ascii_lowercase();
                let now = now_iso(&self.host);
                let mut v = json!({
                    "FunctionUrl": format!("https://{id}.lambda-url.{region}.on.aws/"),
                    "FunctionArn": arn,
                    "AuthType": b["AuthType"],
                    "CreationTime": now,
                    "LastModifiedTime": now,
                    "InvokeMode": b["InvokeMode"].as_str().unwrap_or("BUFFERED"),
                    "_id": id,
                    "_account": account,
                    "_region": region,
                });
                if b["Cors"].is_object() {
                    v["Cors"] = b["Cors"].clone();
                }
                self.host.state.put(NS, sb, &key, v.clone());
                let mut out = public(&v);
                if let Some(o) = out.as_object_mut() {
                    o.remove("LastModifiedTime");
                }
                OpOutput::json_status(201, out)
            }
            "GetFunctionUrlConfig" => OpOutput::json(public(&existing.ok_or_else(missing)?)),
            "UpdateFunctionUrlConfig" => {
                let mut v = existing.ok_or_else(missing)?;
                auth(&b["AuthType"])?;
                for k in ["AuthType", "Cors", "InvokeMode"] {
                    if !b[k].is_null() {
                        v[k] = b[k].clone();
                    }
                }
                v["LastModifiedTime"] = json!(now_iso(&self.host));
                self.host.state.put(NS, sb, &key, v.clone());
                OpOutput::json(public(&v))
            }
            "DeleteFunctionUrlConfig" => {
                self.host.state.delete(NS, sb, &key).ok_or_else(missing)?;
                OpOutput::empty(204)
            }
            "ListFunctionUrlConfigs" => {
                let prefix = format!("{account}/{region}/{name}/");
                let items: Vec<Value> = self
                    .host
                    .state
                    .list(NS, sb, &prefix)
                    .into_iter()
                    .map(|(_, v)| public(&v))
                    .collect();
                OpOutput::json(json!({ "FunctionUrlConfigs": items }))
            }
            _ => return Err(CloudError::not_implemented("lambda", op)),
        })
    }
}

/// Registers `aws:lambda` (by function name or ARN, optionally qualified) and `aws:lambda-url`
/// (by URL ID) with the function host.
pub fn register(lam: &Arc<Lambda>) {
    let me = Arc::downgrade(lam);
    Functions::of(&lam.host).register_target(
        "aws:lambda",
        Arc::new(move |ctx, target, payload| {
            let lam = me.upgrade()?;
            let p: Vec<&str> = target.split(':').collect();
            let ctx = match p.as_slice() {
                ["arn", _, "lambda", region, account, ..] => with_scope(ctx, account, region),
                _ => ctx.clone(),
            };
            lam.prepare_raw(&ctx, target, payload)
        }),
    );
    let me = Arc::downgrade(lam);
    Functions::of(&lam.host).register_target(
        "aws:lambda-url",
        Arc::new(move |ctx, id, payload: Bytes| {
            let lam = me.upgrade()?;
            let (_, v) = lam
                .host
                .state
                .list(NS, &ctx.sandbox, "")
                .into_iter()
                .find(|(_, v)| v["_id"] == id)?;
            let ctx = with_scope(ctx, v["_account"].as_str()?, v["_region"].as_str()?);
            let (name, q) = parse_name(v["FunctionArn"].as_str()?);
            let target = match q {
                Some(q) => format!("{name}:{q}"),
                None => name,
            };
            lam.prepare_raw(&ctx, &target, payload)
        }),
    );
}
