#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::monitor;
use mcle_engine_telemetry::Telemetry;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::Value;
use std::sync::Arc;

/// Logs Ingestion uploads. Without data collection rules to route a stream, `Custom-Name_CL`
/// lands in table `Name_CL` and `Microsoft-Name` in `Name`.
pub struct MonitorIngestion {
    telemetry: Telemetry,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(MonitorIngestion {
        telemetry: Telemetry::new(host),
    })
}

pub fn table_for_stream(stream: &str) -> Option<&str> {
    let t = stream
        .strip_prefix("Custom-")
        .or_else(|| stream.strip_prefix("Microsoft-"))?;
    (!t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then_some(t)
}

#[async_trait::async_trait]
impl ServiceFacade for MonitorIngestion {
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
        if meta.name != "Upload" {
            return Err(CloudError::not_implemented("monitoringestion", meta.name));
        }
        let rule = input.param("ruleId").unwrap_or_default();
        let stream = input.param("stream").unwrap_or_default();
        let table = table_for_stream(stream).ok_or_else(|| {
            CloudError::invalid(format!(
                "Stream '{stream}' is not a Custom- or Microsoft- stream of rule '{rule}'."
            ))
            .with_code("InvalidStream")
        })?;
        let rows = match &input.body {
            Value::Array(items) => items
                .iter()
                .map(|v| v.as_object().cloned())
                .collect::<Option<Vec<_>>>(),
            _ => None,
        }
        .ok_or_else(|| {
            CloudError::invalid("The request body must be a JSON array of objects.")
                .with_code("InvalidPayload")
        })?;
        monitor::append(&self.telemetry, &ctx.sandbox, table, rule, rows)?;
        Ok(OpOutput::empty(204))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams() {
        assert_eq!(table_for_stream("Custom-Orders_CL"), Some("Orders_CL"));
        assert_eq!(table_for_stream("Microsoft-Syslog"), Some("Syslog"));
        assert_eq!(table_for_stream("Orders"), None);
        assert_eq!(table_for_stream("Custom-a/b"), None);
    }
}
