#![forbid(unsafe_code)]
//! AppSync's control plane for GraphQL APIs. The endpoint that answers queries is the
//! `appsyncdata` service, which reads these records.

#[path = "../gen/mod.rs"]
pub mod gen;

mod api;
mod resources;
mod schema;

use mcle_cloud_aws::appsync::Records;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, MutexGuard};

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(AppSync {
        host: host.clone(),
        records: Records::new(host),
        lock: Mutex::new(()),
    })
}

struct AppSync {
    host: Host,
    records: Records,
    /// Serializes changes, so that checks between records hold.
    lock: Mutex<()>,
}

#[async_trait::async_trait]
impl ServiceFacade for AppSync {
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
        let name = meta.name;
        match name {
            "EvaluateCode" => return self.evaluate_code(&input).await.map(OpOutput::json),
            "CreateResolver" | "UpdateResolver" | "CreateFunction" | "UpdateFunction" => {
                self.check_code(&input).await?
            }
            "GetIntrospectionSchema" => return self.introspection_schema(ctx, &input).await,
            "GetType" => return self.get_type(ctx, &input).await.map(OpOutput::json),
            "ListTypes" => return self.list_types(ctx, &input).await.map(OpOutput::json),
            _ => {}
        }
        let _guard = self.lock();
        let i = &input;
        match name {
            "CreateGraphqlApi" => self.create_api(ctx, i),
            "GetGraphqlApi" => self.get_api(ctx, i),
            "ListGraphqlApis" => self.list_apis(ctx, i),
            "UpdateGraphqlApi" => self.update_api(ctx, i),
            "DeleteGraphqlApi" => self.delete_api(ctx, i),
            "GetGraphqlApiEnvironmentVariables" => self.get_variables(ctx, i),
            "PutGraphqlApiEnvironmentVariables" => self.put_variables(ctx, i),
            "TagResource" => self.tag(ctx, i),
            "UntagResource" => self.untag(ctx, i),
            "ListTagsForResource" => self.list_tags(ctx, i),
            "StartSchemaCreation" => self.start_schema(ctx, i),
            "GetSchemaCreationStatus" => self.schema_status(ctx, i),
            "CreateType" => self.create_type(ctx, i),
            "UpdateType" => self.update_type(ctx, i),
            "DeleteType" => self.delete_type(ctx, i),
            "CreateApiKey" => self.create_key(ctx, i),
            "ListApiKeys" => self.list_keys(ctx, i),
            "UpdateApiKey" => self.update_key(ctx, i),
            "DeleteApiKey" => self.delete_key(ctx, i),
            "CreateDataSource" => self.put_data_source(ctx, i, true),
            "UpdateDataSource" => self.put_data_source(ctx, i, false),
            "GetDataSource" => self.get_data_source(ctx, i),
            "ListDataSources" => self.list_data_sources(ctx, i),
            "DeleteDataSource" => self.delete_data_source(ctx, i),
            "CreateFunction" => self.put_function(ctx, i, true),
            "UpdateFunction" => self.put_function(ctx, i, false),
            "GetFunction" => self.get_function(ctx, i),
            "ListFunctions" => self.list_functions(ctx, i),
            "DeleteFunction" => self.delete_function(ctx, i),
            "CreateResolver" => self.put_resolver(ctx, i, true),
            "UpdateResolver" => self.put_resolver(ctx, i, false),
            "GetResolver" => self.get_resolver(ctx, i),
            "ListResolvers" => self.list_resolvers(ctx, i),
            "ListResolversByFunction" => self.list_by_function(ctx, i),
            "DeleteResolver" => self.delete_resolver(ctx, i),
            "EvaluateMappingTemplate" => Err(bad(
                "MCLE does not run VTL mapping templates; use the APPSYNC_JS runtime.",
            )),
            other => Err(CloudError::not_implemented("appsync", other)),
        }
        .map(OpOutput::json)
    }
}

pub(crate) fn bad(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("BadRequestException")
}

pub(crate) fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("NotFoundException")
}

pub(crate) fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

/// A page of `items`, which are sorted by their key; the token is the last key returned.
pub(crate) fn page(
    input: &OpInput,
    member: &str,
    items: Vec<(String, Value)>,
) -> Result<Value, CloudError> {
    let size = match input.query("maxResults") {
        None => 25,
        Some(v) => v
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=25).contains(n))
            .ok_or_else(|| bad("maxResults must be between 1 and 25"))?,
    };
    let after = input.query("nextToken").unwrap_or_default();
    let mut rest = items.into_iter().filter(|(k, _)| k.as_str() > after);
    let mut out = Vec::new();
    let mut last = None;
    for (k, v) in rest.by_ref().take(size) {
        last = Some(k);
        out.push(v);
    }
    let mut body = json!({ member: out });
    if let (Some(_), Some(last)) = (rest.next(), last) {
        body["nextToken"] = json!(last);
    }
    Ok(body)
}

/// `body` without the members that were not sent.
pub(crate) fn only(body: &Value, members: &[&str]) -> Map<String, Value> {
    members
        .iter()
        .filter_map(|m| {
            let v = body.get(*m).filter(|v| !v.is_null())?;
            Some((m.to_string(), v.clone()))
        })
        .collect()
}

/// A name of a data source or function.
pub(crate) fn valid_name(name: &str) -> Result<(), CloudError> {
    let ok = !name.is_empty()
        && name.len() <= 65536
        && name
            .bytes()
            .enumerate()
            .all(|(i, c)| c == b'_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit()));
    ok.then_some(()).ok_or_else(|| {
        bad(format!(
            "'{name}' is not a valid name: [_A-Za-z][_0-9A-Za-z]*"
        ))
    })
}

impl AppSync {
    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 26 lower-case letters and digits, as AppSync's ids are.
    pub(crate) fn new_id(&self) -> String {
        const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
        let bytes = self.host.ids.uuid().into_bytes();
        let mut n = u128::from_le_bytes(bytes);
        (0..26)
            .map(|_| {
                let c = ALPHABET[(n % 32) as usize] as char;
                n = (n / 32) ^ (n << 89);
                c
            })
            .collect()
    }

    /// The record key and record of the API in the path, in the caller's account and region.
    pub(crate) fn api(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(String, Value), CloudError> {
        let id = input.param("apiId").unwrap_or_default();
        self.api_by_id(ctx, id)
    }

    pub(crate) fn api_by_id(
        &self,
        ctx: &RequestContext,
        id: &str,
    ) -> Result<(String, Value), CloudError> {
        let (account, region) = location(ctx);
        let key = format!("{account}/{region}/{id}");
        match self.records.apis.get(&ctx.sandbox, &key) {
            Some(api) if !id.contains('/') => Ok((key, api)),
            _ => Err(missing(format!("GraphQL API {id} not found."))),
        }
    }
}
