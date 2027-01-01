//! The records of documents, commands, maintenance windows and patch baselines, and what their
//! handlers share.

use crate::Ssm;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, CrudRecord, CrudTarget, OpInput, RequestContext, Scope};
use serde_json::{json, Map, Value};

pub(crate) fn error(code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code(code)
}

pub(crate) fn invalid(msg: impl Into<String>) -> CloudError {
    error("ValidationException", msg)
}

pub(crate) fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

pub(crate) fn list(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

pub(crate) fn strings(v: &Value) -> Vec<String> {
    list(v)
        .iter()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect()
}

pub(crate) fn required<'a>(v: &'a Value, k: &str) -> Result<&'a str, CloudError> {
    v.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{k} is required.")))
}

/// The members of `from` named in `keys`, where present.
pub(crate) fn pick(from: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|k| {
                Some((
                    k.to_string(),
                    from.get(*k).filter(|v| !v.is_null())?.clone(),
                ))
            })
            .collect::<Map<_, _>>(),
    )
}

/// One page of `items` under `member`, by `MaxResults` and `NextToken`.
pub(crate) fn page(
    input: &OpInput,
    member: &str,
    items: Vec<Value>,
    (min, max): (u64, u64),
) -> Result<Value, CloudError> {
    let n = match input.body.get("MaxResults").filter(|v| !v.is_null()) {
        Some(v) => v
            .as_u64()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| invalid(format!("MaxResults must be between {min} and {max}.")))?,
        None => max,
    } as usize;
    let start: usize = match input.body["NextToken"].as_str() {
        Some(t) => t
            .parse()
            .map_err(|_| error("InvalidNextToken", "The specified token isn't valid."))?,
        None => 0,
    };
    let total = items.len();
    let mut out = json!({
        member: items.into_iter().skip(start).take(n).collect::<Vec<_>>(),
    });
    if start + n < total {
        out["NextToken"] = json!((start + n).to_string());
    }
    Ok(out)
}

/// The values of each of `Filters`, refusing keys not in `keys`.
pub(crate) fn filters(v: &Value, keys: &[&str]) -> Result<Vec<(String, Vec<String>)>, CloudError> {
    list(v)
        .iter()
        .map(|f| {
            let key = text(f, "Key");
            if !keys.contains(&key) {
                return Err(error(
                    "InvalidFilterKey",
                    format!("The filter key {key:?} is not valid."),
                ));
            }
            Ok((key.to_string(), strings(&f["Values"])))
        })
        .collect()
}

impl Ssm {
    pub(crate) fn account(ctx: &RequestContext) -> String {
        match &ctx.scope {
            Scope::Aws { account, .. } => account.clone(),
            _ => "000000000000".into(),
        }
    }

    pub(crate) fn region(ctx: &RequestContext) -> String {
        match &ctx.scope {
            Scope::Aws { region, .. } => region.clone(),
            _ => "us-east-1".into(),
        }
    }

    pub(crate) fn parent(ctx: &RequestContext) -> String {
        format!("{}/{}", Self::account(ctx), Self::region(ctx))
    }

    pub(crate) fn now(&self) -> Value {
        json!(self.host.clock.now().unix_timestamp_nanos() as f64 / 1e9)
    }

    pub(crate) fn record(&self, ctx: &RequestContext, ty: &str, id: &str) -> Option<CrudRecord> {
        self.generic
            .engine()
            .get(&ctx.sandbox, ty, &format!("{}/{id}", Self::parent(ctx)))
    }

    pub(crate) fn records(&self, ctx: &RequestContext, ty: &str) -> Vec<CrudRecord> {
        self.generic
            .engine()
            .list(&ctx.sandbox, ty, &Self::parent(ctx))
    }

    pub(crate) fn insert(
        &self,
        ctx: &RequestContext,
        ty: &str,
        id: &str,
        body: Value,
    ) -> Result<(), CloudError> {
        let parent = Self::parent(ctx);
        let target = CrudTarget {
            id: format!("{parent}/{id}"),
            name: id.to_string(),
            parent,
        };
        self.generic
            .engine()
            .create(&ctx.sandbox, ty, &target, body)
            .map(|_| ())
    }

    pub(crate) fn store(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        body: Value,
    ) -> Result<(), CloudError> {
        self.generic
            .engine()
            .replace(&ctx.sandbox, rec, body)
            .map(|_| ())
    }

    pub(crate) fn drop_record(&self, ctx: &RequestContext, ty: &str, rec: &CrudRecord) {
        self.generic.engine().delete(&ctx.sandbox, ty, &rec.id);
    }

    /// The record an earlier call with the same `ClientToken` made, refusing a token reused for
    /// another request.
    pub(crate) fn replayed(
        &self,
        ctx: &RequestContext,
        ty: &str,
        b: &Value,
    ) -> Result<Option<String>, CloudError> {
        let Some(token) = b["ClientToken"].as_str() else {
            return Ok(None);
        };
        let Some(rec) = self
            .records(ctx, ty)
            .into_iter()
            .find(|r| r.body["_request"]["ClientToken"] == token)
        else {
            return Ok(None);
        };
        if rec.body["_request"] != *b {
            return Err(error(
                "IdempotentParameterMismatch",
                "The client token was already used for a different request.",
            ));
        }
        Ok(Some(rec.name))
    }

    pub(crate) fn hex(&self, n: usize) -> String {
        self.host
            .ids
            .uuid()
            .to_string()
            .replace('-', "")
            .chars()
            .take(n)
            .collect()
    }

    /// Tags of a document, maintenance window or patch baseline.
    pub(crate) fn resource_tags(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let ty = match text(b, "ResourceType") {
            "Document" => "document",
            "MaintenanceWindow" => "maintenance_window",
            "PatchBaseline" => "patch_baseline",
            other => {
                return Err(error(
                    "InvalidResourceType",
                    format!("MCLE keeps no tags on a {other}."),
                ))
            }
        };
        let rec = self
            .record(ctx, ty, text(b, "ResourceId"))
            .ok_or_else(|| error("InvalidResourceId", "The resource ID is not valid."))?;
        let mut tags = list(&rec.body["_tags"]);
        match op {
            "ListTagsForResource" => return Ok(json!({ "TagList": tags })),
            "AddTagsToResource" => {
                for tag in list(&b["Tags"]) {
                    tags.retain(|t| t["Key"] != tag["Key"]);
                    tags.push(tag);
                }
            }
            _ => {
                let keys = strings(&b["TagKeys"]);
                tags.retain(|t| !keys.iter().any(|k| t["Key"] == k.as_str()));
            }
        }
        let mut body = rec.body.clone();
        body["_tags"] = json!(tags);
        self.store(ctx, rec, body)?;
        Ok(json!({}))
    }
}

/// Whether a `tag:<key>` or `tag-key` filter matches the tags.
pub(crate) fn tag_filter(tags: &Value, key: &str, values: &[String]) -> bool {
    list(tags).iter().any(|t| match key.strip_prefix("tag:") {
        Some(k) => t["Key"] == k && values.iter().any(|v| t["Value"] == v.as_str()),
        None => values.iter().any(|v| t["Key"] == v.as_str()),
    })
}
