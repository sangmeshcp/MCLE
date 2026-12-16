#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{defaults, Kind, Ocids};
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

static KINDS: [Kind; 2] = [
    Kind::new("LogGroup", "LogGroups", "logGroupId", "loggroup", "ACTIVE"),
    Kind::new("Log", "Logs", "logId", "log", "ACTIVE"),
];

/// Logging management: log groups and the logs in them.
pub struct Logging {
    ocids: Ocids,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Logging {
        ocids: Ocids::new(host),
    })
}

fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    match kind.noun {
        "LogGroup" => defaults(b, json!({"description": null})),
        "Log" => defaults(
            b,
            json!({"isEnabled": true, "retentionDuration": 30, "configuration": null}),
        ),
        _ => {}
    }
    Ok(())
}

impl Logging {
    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(out) = self.ocids.serve_work_requests(ctx, op, input) {
            return out;
        }
        let mut input = input.clone();
        match op {
            "CreateLog" => {
                input.body["logGroupId"] = json!(input.param("logGroupId"));
                self.ocids.inherit(
                    ctx,
                    &KINDS[0],
                    &mut input.body,
                    "logGroupId",
                    &["compartmentId"],
                )?;
                self.ocids.refuse_duplicate(
                    ctx,
                    &KINDS[1],
                    &input.body,
                    "displayName",
                    "logGroupId",
                )?;
            }
            "CreateLogGroup" => {
                self.ocids.refuse_duplicate(
                    ctx,
                    &KINDS[0],
                    &input.body,
                    "displayName",
                    "compartmentId",
                )?;
            }
            "DeleteLogGroup" => {
                let id = input.param("logGroupId").unwrap_or_default();
                self.ocids
                    .refuse_children(ctx, &KINDS[1], "logGroupId", id)?;
            }
            _ => {}
        }
        let mut out = self
            .ocids
            .serve(ctx, &KINDS, op, &input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("logging", op)))?;
        if matches!(
            op,
            "CreateLog"
                | "UpdateLog"
                | "DeleteLog"
                | "CreateLogGroup"
                | "UpdateLogGroup"
                | "DeleteLogGroup"
        ) {
            out.status = 202;
            out.body = Body::Empty;
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Logging {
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
        self.handle(ctx, meta.name, &input)
    }
}
