#![forbid(unsafe_code)]
//! An AppSync API's GraphQL endpoint: authorizes the request, executes it against the stored
//! schema and runs the resolvers attached to its fields.

#[path = "../gen/mod.rs"]
pub mod gen;

mod auth;
mod run;
mod source;

use mcle_cloud_aws::appsync::{scalars, Records};
use mcle_engine_graphql as graphql;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(AppSyncData {
        host: host.clone(),
        records: Records::new(host),
    })
}

struct AppSyncData {
    host: Host,
    records: Records,
}

/// The API a request is for.
pub(crate) struct Api {
    /// `{account}/{region}/{apiId}`, the prefix of its records.
    pub key: String,
    pub id: String,
    pub account: String,
    pub region: String,
    pub record: Value,
}

impl Api {
    pub fn arn(&self) -> &str {
        self.record["arn"].as_str().unwrap_or_default()
    }
}

fn reply(status: u16, body: &Value) -> OpOutput {
    OpOutput {
        status,
        headers: vec![
            ("access-control-allow-origin".into(), "*".into()),
            (
                "content-type".into(),
                "application/json; charset=UTF-8".into(),
            ),
        ],
        body: Body::Text {
            content_type: "application/json; charset=UTF-8".into(),
            data: body.to_string(),
        },
    }
}

fn refused(status: u16, kind: &str, message: &str) -> OpOutput {
    reply(
        status,
        &json!({"errors": [{"errorType": kind, "message": message}]}),
    )
}

fn invalid_request(message: &str) -> OpOutput {
    reply(
        200,
        &json!({"data": null, "errors": [{"message": message}]}),
    )
}

#[async_trait::async_trait]
impl ServiceFacade for AppSyncData {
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
        match meta.name {
            "GraphqlRequest" => Ok(self.graphql(ctx, &input).await),
            "GraphqlPreflight" => {
                let mut out = reply(200, &json!({}));
                out.headers.extend([
                    ("access-control-allow-methods".into(), "POST".into()),
                    ("access-control-allow-headers".into(), "*".into()),
                ]);
                Ok(out)
            }
            // The gateway has made the check by now.
            "AuthorizeField" => Ok(OpOutput::json(json!({}))),
            name => Err(CloudError::not_implemented("appsync", name)),
        }
    }
}

/// Whether the document asks about the schema itself.
fn introspective(selections: &[graphql::Selection]) -> bool {
    selections.iter().any(|s| match s {
        graphql::Selection::Field(f) => {
            f.name == "__schema" || f.name == "__type" || introspective(&f.selections)
        }
        graphql::Selection::Inline { selections, .. } => introspective(selections),
        graphql::Selection::Spread { .. } => false,
    })
}

impl AppSyncData {
    fn find(&self, ctx: &RequestContext, id: &str) -> Option<Api> {
        let (key, record) = self.records.find_api(&ctx.sandbox, id)?;
        let mut parts = key.split('/');
        let account = parts.next()?.to_string();
        let region = parts.next()?.to_string();
        Some(Api {
            id: id.to_string(),
            account,
            region,
            record,
            key,
        })
    }

    async fn graphql(&self, ctx: &RequestContext, input: &OpInput) -> OpOutput {
        let id = input.param("apiId").unwrap_or_default();
        let Some(api) = self.find(ctx, id) else {
            return refused(404, "NotFoundException", "The GraphQL API does not exist.");
        };
        let body: Value = serde_json::from_slice(&input.raw).unwrap_or(Value::Null);
        let Some(query) = body["query"].as_str() else {
            return refused(
                400,
                "MalformedHttpRequestException",
                "The request must be a JSON object with a query.",
            );
        };
        let variables = match &body["variables"] {
            Value::Object(o) => o.clone(),
            Value::String(s) => serde_json::from_str(s).unwrap_or_default(),
            _ => Default::default(),
        };
        let operation = body["operationName"].as_str();
        let caller = match self
            .authenticate(ctx, &api, input, query, &variables, operation)
            .await
        {
            Ok(c) => c,
            Err(()) => {
                return refused(
                    401,
                    "UnauthorizedException",
                    "You are not authorized to make this call.",
                )
            }
        };
        let sdl = self
            .records
            .schemas
            .get(&ctx.sandbox, &api.key)
            .and_then(|s| s["sdl"].as_str().map(str::to_string))
            .unwrap_or_default();
        let Ok(schema) = graphql::Schema::parse(&sdl, &scalars()) else {
            return invalid_request("The API has no valid schema.");
        };
        let doc = match graphql::parse_document(query) {
            Ok(d) => d,
            Err(e) => return invalid_request(&format!("Syntax error: {e}")),
        };
        let chosen = match graphql::select_operation(&doc, operation) {
            Ok(o) => o,
            Err(e) => return invalid_request(&e),
        };
        if chosen.kind == graphql::OperationKind::Subscription {
            return invalid_request("MCLE does not serve subscriptions.");
        }
        let introspects = introspective(&chosen.selections)
            || doc.fragments.values().any(|f| introspective(&f.selections));
        if introspects && api.record["introspectionConfig"] == "DISABLED" {
            return invalid_request("Introspection is disabled for this API.");
        }
        let mut resolver = run::Resolver::new(self, ctx, &api, &schema, input, caller);
        let response = graphql::execute(&schema, &doc, operation, &variables, &mut resolver).await;
        reply(200, &response.body())
    }
}
