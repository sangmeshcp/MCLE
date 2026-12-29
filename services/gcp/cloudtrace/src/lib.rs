#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::telemetry::{span_from_v2, span_to_v2};
use mcle_engine_telemetry::Telemetry;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// Cloud Trace v2 span ingestion into the telemetry engine; v1 reads them back.
pub struct CloudTrace {
    telemetry: Telemetry,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CloudTrace {
        telemetry: Telemetry::new(host),
    })
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg)
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for CloudTrace {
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
        let project = input.param("projectsId").unwrap_or_default();
        match meta.name {
            "projects.traces.batchWrite" => {
                let spans = input.body["spans"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|s| span_from_v2(project, s).map_err(invalid))
                    .collect::<Result<Vec<_>, _>>()?;
                if spans.is_empty() {
                    return Err(invalid("At least one span is required."));
                }
                self.telemetry.put_spans(&ctx.sandbox, spans)?;
                Ok(OpOutput::json(json!({})))
            }
            "projects.traces.spans.createSpan" => {
                let mut body = input.body.clone();
                let name = format!(
                    "projects/{project}/traces/{}/spans/{}",
                    input.param("tracesId").unwrap_or_default(),
                    input.param("spansId").unwrap_or_default()
                );
                if body["name"].as_str().is_some_and(|n| n != name) {
                    return Err(invalid("The span name does not match the request path."));
                }
                body["name"] = Value::from(name);
                let span = span_from_v2(project, &body).map_err(invalid)?;
                let out = span_to_v2(&span);
                self.telemetry.put_spans(&ctx.sandbox, vec![span])?;
                Ok(OpOutput::json(out))
            }
            other => Err(CloudError::not_implemented("cloudtrace", other)),
        }
    }
}
