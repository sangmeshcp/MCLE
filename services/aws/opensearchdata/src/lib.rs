#![forbid(unsafe_code)]
//! The endpoints of OpenSearch Service domains: requests the pipeline has already authorised
//! against the access policy and identity policies, forwarded to the domain's OpenSearch server.

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine as _;
use mcle_cloud_aws::es;
use mcle_engine_crud::CrudEngine;
use mcle_engine_dbserver::{DbServers, Engine, Spec};
use mcle_engine_upstream as upstream;
use mcle_sdk::util::percent_encode;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

const MAX_RESPONSE: usize = 100 * 1024 * 1024;
const REQUEST_HEADERS: [&str; 5] = [
    "content-type",
    "content-encoding",
    "accept",
    "accept-encoding",
    "x-opaque-id",
];
const RESPONSE_HEADERS: [&str; 4] = ["content-encoding", "warning", "x-opaque-id", "location"];

pub struct Endpoints {
    host: Host,
    crud: CrudEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Endpoints {
        host: host.clone(),
        crud: CrudEngine::new(host),
    })
}

fn message(status: u16, text: impl Into<String>) -> OpOutput {
    OpOutput::json_status(status, json!({ "Message": text.into() }))
}

impl Endpoints {
    async fn forward(&self, ctx: &RequestContext, input: &OpInput) -> OpOutput {
        let account = match &ctx.scope {
            Scope::Aws { account, .. } => account.as_str(),
            _ => "",
        };
        let region = input.param("r").unwrap_or_default();
        let name = input.param("domain").unwrap_or_default();
        let Some(record) = es::find(&self.crud, &ctx.sandbox, account, region, name) else {
            return message(404, format!("Domain not found: {name}"));
        };
        let domain = &record.body;
        match domain["_state"].as_str().unwrap_or_default() {
            "ready" => {}
            "starting" => return message(503, "The domain is still being created."),
            "failed" => {
                return message(503, domain["_error"].as_str().unwrap_or_default());
            }
            _ => {
                let why = domain["_error"].as_str().unwrap_or(
                    "MCLE: this domain has no server; start MCLE with --sidecars or set \
                     MCLE_EXTERNAL_OPENSEARCH_URL",
                );
                return message(501, why);
            }
        }
        // Returns the running server, starting one for a domain loaded from a snapshot.
        let spec =
            Spec::new(Engine::Opensearch).version(domain["_version"].as_str().unwrap_or_default());
        let key = domain["_server"].as_str().unwrap_or_default();
        let server = match DbServers::of(&self.host).ensure(key, &spec).await {
            Ok(Some(server)) => server,
            Ok(None) => return message(501, "MCLE: no OpenSearch server is configured"),
            Err(e) => return message(503, e),
        };

        // The path as sent, after the prefix the adapter added, so that the server reads the
        // same names that were authorised.
        let path = input
            .path
            .strip_prefix(es::PREFIX)
            .map(|p| p.splitn(3, '/').nth(2).unwrap_or_default())
            .unwrap_or_default();
        let mut target = format!("/{path}");
        for (i, (k, v)) in input.query.iter().enumerate() {
            target.push(if i == 0 { '?' } else { '&' });
            target.push_str(&percent_encode(k));
            if !v.is_empty() {
                target.push('=');
                target.push_str(&percent_encode(v));
            }
        }
        let mut headers: Vec<(String, String)> = REQUEST_HEADERS
            .iter()
            .filter_map(|h| Some((h.to_string(), input.header(h)?.to_string())))
            .collect();
        headers.push(("content-length".into(), input.raw.len().to_string()));
        if !server.user.is_empty() {
            let basic = base64::engine::general_purpose::STANDARD
                .encode(format!("{}:{}", server.user, server.password));
            headers.push(("authorization".into(), format!("Basic {basic}")));
        }
        let reply = upstream::forward(
            (&server.host, server.port),
            &input.method,
            &target,
            &headers,
            input.raw.clone(),
            MAX_RESPONSE,
        )
        .await;
        let (status, head, body) = match reply {
            Ok(r) => r,
            Err(e) => return message(502, e.message),
        };
        let header = |name: &str| head.get(name).and_then(|v| v.to_str().ok());
        let body = if body.is_empty() {
            Body::Empty
        } else {
            Body::Bytes {
                content_type: header("content-type")
                    .unwrap_or("application/json")
                    .to_string(),
                data: body,
            }
        };
        OpOutput {
            status,
            headers: RESPONSE_HEADERS
                .iter()
                .filter_map(|h| Some((h.to_string(), header(h)?.to_string())))
                .collect(),
            body,
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Endpoints {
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
        _op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        Ok(self.forward(ctx, &input).await)
    }
}
