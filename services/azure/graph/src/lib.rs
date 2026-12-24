//! Microsoft Graph v1.0: app registrations, service principals and app role assignments, users
//! and groups. Every call needs a Graph access token signed by MCLE; what the caller may do is
//! the Azure evaluator's judgement of the app roles granted to it.

#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod apps_ops;
mod principal_ops;
mod user_ops;

use mcle_cloud_azure::{apps, tokens, DEFAULT_TENANT};
use mcle_engine_directory::Directory;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const MAX_PAGE: usize = 999;

pub struct Graph {
    host: Host,
    dir: Directory,
    /// Writes read a record and put it back.
    writes: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Graph {
        host: host.clone(),
        dir: Directory::new(host),
        writes: Mutex::new(()),
    })
}

type Result<T> = std::result::Result<T, CloudError>;

fn bad(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("Request_BadRequest")
}

fn not_found(id: &str) -> CloudError {
    CloudError::not_found(format!(
        "Resource '{id}' does not exist or one of its queried reference-property objects are not present."
    ))
    .with_code("Request_ResourceNotFound")
}

fn exists(message: &str) -> CloudError {
    bad(message).with_code("Request_MultipleObjectsWithSameKeyValue")
}

fn internal<E>(_: E) -> CloudError {
    CloudError::internal("the directory could not be written")
}

/// Refuses every member the operation does not implement.
fn only(body: &Value, allowed: &[&str]) -> Result<()> {
    let object = body
        .as_object()
        .ok_or_else(|| bad("A JSON object is required."))?;
    match object
        .keys()
        .find(|k| !allowed.contains(&k.as_str()) && !k.starts_with("@odata."))
    {
        Some(k) => Err(bad(format!("MCLE does not support the property '{k}'."))),
        None => Ok(()),
    }
}

fn text<'a>(body: &'a Value, key: &str) -> Result<&'a str> {
    body[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 1024)
        .ok_or_else(|| bad(format!("A value is required for property '{key}'.")))
}

/// The value of a flag, `default` when absent.
fn flag(body: &Value, key: &str, default: bool) -> Result<bool> {
    match &body[key] {
        Value::Null => Ok(default),
        v => v
            .as_bool()
            .ok_or_else(|| bad(format!("Property '{key}' must be a boolean."))),
    }
}

fn param<'a>(input: &'a OpInput, key: &str) -> Result<&'a str> {
    input.param(key).ok_or_else(|| not_found(key))
}

fn project(item: &Value, select: Option<&str>) -> Value {
    let Some(select) = select else {
        return item.clone();
    };
    let wanted: Vec<&str> = select.split(',').map(str::trim).collect();
    Value::Object(
        item.as_object()
            .into_iter()
            .flatten()
            .filter(|(k, _)| wanted.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
}

/// A collection response: `$filter`, `$select`, `$top` and `$skiptoken` over items in id order.
fn page(input: &OpInput, base: &str, path: &str, mut items: Vec<Value>) -> Result<Value> {
    if let Some((k, _)) = input.query.iter().find(|(k, _)| {
        k.starts_with('$') && !["$filter", "$select", "$top", "$skiptoken"].contains(&k.as_str())
    }) {
        return Err(
            bad(format!("MCLE does not support the query option '{k}'."))
                .with_code("Request_UnsupportedQuery"),
        );
    }
    if let Some(filter) = input.query("$filter") {
        let unsupported = || {
            bad("MCLE supports only $filter=<property> eq '<value>'.")
                .with_code("Request_UnsupportedQuery")
        };
        let (property, rest) = filter.split_once(" eq ").ok_or_else(unsupported)?;
        if ![
            "appId",
            "displayName",
            "userPrincipalName",
            "mail",
            "id",
            "mailNickname",
        ]
        .contains(&property)
        {
            return Err(unsupported());
        }
        let value = rest
            .strip_prefix('\'')
            .and_then(|v| v.strip_suffix('\''))
            .ok_or_else(unsupported)?
            .replace("''", "'")
            .to_lowercase();
        items.retain(|i| {
            i[property]
                .as_str()
                .is_some_and(|v| v.to_lowercase() == value)
        });
    }
    items.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    let top = match input.query("$top") {
        Some(t) => t
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=MAX_PAGE).contains(n))
            .ok_or_else(|| bad("$top must be between 1 and 999."))?,
        None => 100,
    };
    if let Some(after) = input.query("$skiptoken") {
        items.retain(|i| i["id"].as_str().is_some_and(|id| id > after));
    }
    let more = items.len() > top;
    items.truncate(top);
    let select = input.query("$select");
    let mut out = json!({"value": items.iter().map(|i| project(i, select)).collect::<Vec<_>>()});
    if let (true, Some(last)) = (more, items.last().and_then(|i| i["id"].as_str())) {
        // Ids are UUIDs, which need no encoding.
        let mut next = format!("{base}{path}?$top={top}&$skiptoken={last}");
        for key in ["$filter", "$select"] {
            if let Some(v) = input.query(key) {
                let encoded: String = v.bytes().map(|b| format!("%{b:02X}")).collect();
                next.push_str(&format!("&{key}={encoded}"));
            }
        }
        out["@odata.nextLink"] = json!(next);
    }
    Ok(out)
}

fn created(body: Value) -> OpOutput {
    OpOutput::json_status(201, body)
}

impl Graph {
    /// The claims of the request's access token: signed by MCLE, unexpired, and for Graph.
    fn caller(&self, input: &OpInput) -> Result<Value> {
        let refused = |m: &str| {
            CloudError::new(mcle_sdk::error::ErrorKind::Unauthenticated, m)
                .with_code("InvalidAuthenticationToken")
        };
        let claims = input
            .header("authorization")
            .and_then(mcle_identity::bearer)
            .and_then(tokens::verify)
            .ok_or_else(|| refused("Access token validation failure."))?;
        if claims["exp"]
            .as_i64()
            .is_none_or(|e| e <= self.host.clock.now().unix_timestamp())
        {
            return Err(refused("Access token has expired."));
        }
        if !claims["aud"]
            .as_str()
            .is_some_and(|a| apps::GRAPH_AUDIENCES.contains(&a))
        {
            return Err(refused(
                "Access token validation failure. Invalid audience.",
            ));
        }
        Ok(claims)
    }

    /// A token of an app registered in another sandbox is that sandbox's.
    fn same_sandbox(&self, ctx: &RequestContext, claims: &Value) -> Result<()> {
        match claims["appid"].as_str() {
            Some(id) if apps::registered_elsewhere(&self.host, &ctx.sandbox, id) => {
                Err(CloudError::new(
                    mcle_sdk::error::ErrorKind::Unauthenticated,
                    "Access token validation failure. The application is not of this directory.",
                )
                .with_code("InvalidAuthenticationToken"))
            }
            _ => Ok(()),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Graph {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(&self, ctx: &RequestContext, op: OpId, input: OpInput) -> Result<OpOutput> {
        let claims = self.caller(&input)?;
        self.same_sandbox(ctx, &claims)?;
        let tenant = claims["tid"].as_str().unwrap_or(DEFAULT_TENANT).to_string();
        let writes = !matches!(input.method.as_str(), "GET" | "HEAD");
        let _guard = writes.then(|| self.writes.lock().unwrap_or_else(|p| p.into_inner()));
        let call = Call {
            ctx,
            tenant,
            input: &input,
            claims,
        };
        match self.applications(op, &call) {
            Some(r) => r,
            None => match self.service_principals(op, &call) {
                Some(r) => r,
                None => self
                    .users_and_groups(op, &call)
                    .unwrap_or_else(|| Err(CloudError::not_implemented(&ctx.service, &ctx.op))),
            },
        }
    }
}

struct Call<'a> {
    ctx: &'a RequestContext,
    tenant: String,
    input: &'a OpInput,
    claims: Value,
}
