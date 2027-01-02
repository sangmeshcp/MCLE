#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod inventory;
mod query;

use mcle_cloud_azure::rbac;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CallTarget, CloudAdapter, CloudError, CloudId, Host, InternalCall, OpId, OpInput, OpMeta,
    OpOutput, RequestContext, ResourceId, RouteTable, ServiceFacade, ServiceManifest,
};
use query::{Query, Table};
use serde_json::{json, Value};
use std::sync::Arc;

const MAX_PAGE: u64 = 1000;

pub struct ResourceGraph {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ResourceGraph {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

fn bad(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

/// A continuation token: the offset of the next page, tied to the query it continues.
fn token(query: &str, subscriptions: &[String], offset: usize) -> String {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for b in query
        .bytes()
        .chain(subscriptions.iter().flat_map(|s| s.bytes().chain([0])))
    {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{offset:x}.{h:016x}")
}

struct Options {
    top: usize,
    skip: usize,
    table: bool,
}

fn options(input: &OpInput, query: &str, subs: &[String]) -> Result<Options, CloudError> {
    let old = input.query("api-version").is_some_and(|v| v < "2020");
    let mut out = Options {
        top: MAX_PAGE as usize,
        skip: 0,
        table: old,
    };
    let o = &input.body["options"];
    if o.is_null() {
        return Ok(out);
    }
    let o = o
        .as_object()
        .ok_or_else(|| bad("BadRequest", "`options` must be an object"))?;
    let mut skip = None;
    for (k, v) in o {
        if v.is_null() {
            continue;
        }
        match k.as_str() {
            "$top" => {
                out.top = v
                    .as_u64()
                    .filter(|n| (1..=MAX_PAGE).contains(n))
                    .ok_or_else(|| bad("BadRequest", "`$top` must be between 1 and 1000"))?
                    as usize;
            }
            "$skip" => {
                skip = Some(
                    v.as_u64()
                        .ok_or_else(|| bad("BadRequest", "`$skip` must be 0 or more"))?
                        as usize,
                );
            }
            "$skipToken" => {
                let sent = v.as_str().unwrap_or_default();
                let offset = sent
                    .split_once('.')
                    .and_then(|(o, _)| usize::from_str_radix(o, 16).ok())
                    .filter(|o| token(query, subs, *o) == sent)
                    .ok_or_else(|| {
                        bad(
                            "BadRequest",
                            "`$skipToken` is not a token returned for this query and these subscriptions",
                        )
                    })?;
                out.skip = offset;
            }
            "resultFormat" => {
                out.table = match v.as_str() {
                    Some("table") => true,
                    Some("objectArray") => false,
                    _ => {
                        return Err(bad(
                            "BadRequest",
                            "`resultFormat` must be `table` or `objectArray`",
                        ))
                    }
                };
            }
            // Every subscription is readable, so partial results never arise.
            "allowPartialScopes" if v.is_boolean() => {}
            "authorizationScopeFilter" if v.as_str() == Some("AtScopeAndBelow") => {}
            _ => {
                return Err(bad(
                    "BadRequest",
                    format!("MCLE does not support the query option `{k}` with this value"),
                ))
            }
        }
    }
    if let Some(n) = skip {
        out.skip = n;
    }
    Ok(out)
}

impl ResourceGraph {
    /// Drop the rows the caller may not read. Without role assignments nothing is restricted.
    async fn readable(
        &self,
        ctx: &RequestContext,
        rows: Vec<inventory::Row>,
    ) -> Result<Vec<inventory::Row>, CloudError> {
        let sb = &ctx.sandbox;
        if rbac::assignments(&self.host).list(sb, "").is_empty()
            && rbac::deny_assignments(&self.host).list(sb, "").is_empty()
        {
            return Ok(rows);
        }
        let invoker = self.host.invoker()?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let call = InternalCall {
                cloud: CloudId::AZURE,
                target: CallTarget::Op {
                    service: "resourcegraph".into(),
                    op: row.check.into(),
                    path_params: Vec::new(),
                },
                sandbox: sb.clone(),
                principal: ctx.principal.clone(),
                scope: ctx.scope.clone(),
                query: Vec::new(),
                headers: Vec::new(),
                body: json!({"resourceId": row.id}),
                raw: Default::default(),
                origin: ResourceId::ArmId(row.id.clone()),
                depth: 1,
            };
            match invoker.call(call).await {
                Ok(_) => out.push(row),
                Err(e) if e.kind == ErrorKind::AccessDenied => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    async fn resources(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let text = input.body["query"]
            .as_str()
            .filter(|q| !q.trim().is_empty())
            .ok_or_else(|| bad("BadRequest", "`query` is required"))?;
        for (k, v) in input.body.as_object().into_iter().flatten() {
            let empty = v.is_null() || v.as_array().is_some_and(Vec::is_empty);
            if !matches!(k.as_str(), "query" | "subscriptions" | "options") && !empty {
                return Err(bad(
                    "BadRequest",
                    format!("MCLE does not support `{k}` in a Resource Graph query"),
                ));
            }
        }
        let subs: Vec<String> = match &input.body["subscriptions"] {
            Value::Null => Vec::new(),
            v => v
                .as_array()
                .and_then(|a| {
                    a.iter()
                        .map(|s| s.as_str().map(str::to_ascii_lowercase))
                        .collect()
                })
                .ok_or_else(|| bad("BadRequest", "`subscriptions` must be a list of strings"))?,
        };
        let opts = options(input, text, &subs)?;
        let refused = |e: String| bad("InvalidQuery", format!("MCLE cannot run this query: {e}."));
        let query = Query::parse(text).map_err(refused)?;
        let rows = inventory::rows(&self.engine, &self.host, &ctx.sandbox, query.table, &subs);
        let rows = self.readable(ctx, rows).await?;
        let table = query.run(inventory::table(rows)).map_err(refused)?;
        Ok(OpOutput::json(respond(&table, &opts, text, &subs)))
    }
}

fn respond(table: &Table, opts: &Options, query: &str, subs: &[String]) -> Value {
    let total = table.rows.len();
    let from = opts.skip.min(total);
    let to = from.saturating_add(opts.top).min(total);
    let page = &table.rows[from..to];
    let data = if opts.table {
        json!({
            "columns": table.columns.iter()
                .map(|c| json!({"name": c.name, "type": c.ty.column_type()}))
                .collect::<Vec<_>>(),
            "rows": page,
        })
    } else {
        Value::Array(page.iter().map(|r| table.object(r)).collect())
    };
    let more = to < total;
    // A next page needs the `id` column and a query that did not limit its own rows.
    let pageable = !table.limited && table.columns.iter().any(|c| c.name == "id");
    let mut out = json!({
        "totalRecords": total,
        "count": page.len(),
        "data": data,
        "facets": [],
        "resultTruncated": if more && !pageable { "true" } else { "false" },
    });
    if more && pageable {
        out["$skipToken"] = json!(token(query, subs, to));
    }
    out
}

#[async_trait::async_trait]
impl ServiceFacade for ResourceGraph {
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
        use gen::op::*;
        match op {
            RESOURCES => {
                if input.query("api-version").is_none() {
                    return Err(bad(
                        "MissingApiVersionParameter",
                        "The api-version query parameter (?api-version=) is required for all requests.",
                    ));
                }
                self.resources(ctx, &input).await
            }
            // Reaching the handler is the answer: the pipeline has authorized the caller.
            MCLE_CHECK_READ_RESOURCE | MCLE_CHECK_READ_GROUP | MCLE_CHECK_READ_SUBSCRIPTION => {
                Ok(OpOutput::empty(200))
            }
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }
}
