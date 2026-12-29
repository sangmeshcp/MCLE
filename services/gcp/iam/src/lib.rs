#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod accounts;
mod pools;
mod roles;
mod x509;

use mcle_cloud_gcp::iam;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub struct Iam {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Iam { host: host.clone() })
}

fn error(kind: ErrorKind, status: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(status)
}

fn not_found(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::NotFound, "NOT_FOUND", msg)
}

fn failed_precondition(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::InvalidArgument, "FAILED_PRECONDITION", msg)
}

/// One page of `items` as `{field: [...], nextPageToken}`.
fn page(
    input: &OpInput,
    field: &str,
    items: Vec<Value>,
    default: usize,
) -> Result<Value, CloudError> {
    let size = input
        .query("pageSize")
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(default)
        .min(1000);
    let start = match input.query("pageToken").filter(|t| !t.is_empty()) {
        Some(t) => t.parse::<usize>().map_err(|_| {
            error(
                ErrorKind::InvalidArgument,
                "INVALID_ARGUMENT",
                "Invalid page token.",
            )
        })?,
        None => 0,
    };
    let end = start.saturating_add(size).min(items.len());
    let mut body = json!({ field: items.get(start.min(end)..end).unwrap_or_default() });
    if end < items.len() {
        body["nextPageToken"] = json!(end.to_string());
    }
    Ok(body)
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Iam {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if meta.name.contains(".roles.") {
            return self.role_op(ctx, meta.name, &input).map(OpOutput::json);
        }
        if meta.name == "projects.locations.workloadIdentityPools.listAttestationRules" {
            self.pool_op(ctx, "projects.locations.workloadIdentityPools.get", &input)?;
            return Ok(OpOutput::json(json!({})));
        }
        if meta.name.contains(".workloadIdentityPools.") {
            return self.pool_op(ctx, meta.name, &input).map(OpOutput::json);
        }
        let op = meta.name.trim_start_matches("projects.serviceAccounts.");
        if op.ends_with("IamPolicy") || op == "testIamPermissions" {
            let account = self.find(ctx, &input)?;
            let name = account["name"].as_str().unwrap_or_default().to_string();
            if let Some(out) = iam::serve_policy_op(&self.host, ctx, meta.name, &name, &input) {
                return out;
            }
        }
        self.account_op(ctx, op, &input).map(OpOutput::json)
    }
}
