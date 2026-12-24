#![forbid(unsafe_code)]
//! The API Gateway Management API: sends to, describes and closes the open connections of
//! WebSocket APIs.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::apigw::{self, API_PARAM, NS, STAGE_PARAM};
use mcle_cloud_aws::websocket::{self as ws, Command, Connection};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, Message, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

pub struct ManagementApi {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ManagementApi { host: host.clone() })
}

fn forbidden() -> CloudError {
    CloudError::access_denied("Forbidden").with_code("ForbiddenException")
}

fn gone() -> CloudError {
    CloudError::not_found("Gone")
        .with_code("GoneException")
        .with_status(410)
}

fn timestamp(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

impl ManagementApi {
    /// The connection a request names, on the API and stage it was sent to. The caller was
    /// authorized for that API in its own account and region, so nothing else is reachable.
    fn connection(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(String, Arc<Connection>), CloudError> {
        let Scope::Aws { account, region } = &ctx.scope else {
            return Err(forbidden());
        };
        let api = input.query(API_PARAM).ok_or_else(forbidden)?;
        let stage = input.query(STAGE_PARAM).ok_or_else(forbidden)?;
        let doc = self
            .host
            .state
            .get(NS, &ctx.sandbox, &format!("{account}/{region}/{api}"))
            .filter(|d| apigw::is_websocket(&d["api"]))
            .ok_or_else(forbidden)?;
        if doc["stages"].get(stage).is_none() {
            return Err(forbidden());
        }
        let id = input.param("ConnectionId").unwrap_or_default();
        let c = ws::connection(&self.host, &ctx.sandbox, id)
            .filter(|c| {
                c.api_id == api
                    && c.stage == stage
                    && c.account == *account
                    && c.region == *region
            })
            .ok_or_else(gone)?;
        Ok((id.to_string(), c))
    }

    fn run(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let (id, c) = self.connection(ctx, input)?;
        match ctx.op.as_str() {
            "PostToConnection" => {
                if input.raw.len() > ws::LIMITS.max_message {
                    return Err(CloudError::invalid("the data exceeds 128 KB")
                        .with_code("PayloadTooLargeException")
                        .with_status(413));
                }
                let message = match std::str::from_utf8(&input.raw) {
                    Ok(s) => Message::Text(s.to_string()),
                    Err(_) => Message::Binary(input.raw.clone()),
                };
                if !c.command(Command::Send(message)) {
                    return Err(CloudError::new(
                        ErrorKind::Throttled,
                        "the connection's buffer is full",
                    )
                    .with_code("LimitExceededException"));
                }
                Ok(OpOutput::empty(200))
            }
            "GetConnection" => Ok(OpOutput::json(json!({
                "connectedAt": timestamp(c.connected_at),
                "identity": { "sourceIp": c.source_ip, "userAgent": c.user_agent },
                "lastActiveAt": timestamp(c.last_active()),
            }))),
            "DeleteConnection" => {
                // A full queue would lose the request; the client reads and it frees up.
                if !c.command(Command::Close) {
                    return Err(CloudError::new(
                        ErrorKind::Throttled,
                        "the connection's buffer is full",
                    )
                    .with_code("LimitExceededException"));
                }
                ws::remove(&self.host, &ctx.sandbox, &id);
                Ok(OpOutput::empty(204))
            }
            op => Err(CloudError::not_implemented(&ctx.service, op)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ManagementApi {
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
        self.run(ctx, &input)
    }
}
