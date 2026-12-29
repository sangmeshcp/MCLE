#![forbid(unsafe_code)]
//! Data Factory factories and what they hold, as records. Nothing runs.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::records::{Records, Rules};
use mcle_sdk::{CloudAdapter, CloudError, Host, OpInput, OpOutput, RequestContext, ServiceFacade};
use serde_json::{json, Value};
use std::sync::Arc;

struct DataFactory;

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Records::facade(
        host,
        adapter,
        &gen::MANIFEST,
        &gen::ROUTES,
        &gen::OPS,
        &gen::CRUD_RESOURCES,
        Box::new(DataFactory),
    )
}

impl Rules for DataFactory {
    fn created(&self, _resource: &str) -> u16 {
        200
    }

    fn check(
        &self,
        resource: &str,
        input: &OpInput,
        _previous: Option<&Value>,
    ) -> Result<(), CloudError> {
        let properties = &input.body["properties"];
        let typed = matches!(
            resource,
            "linked_service" | "dataset" | "data_flow" | "adf_trigger" | "integration_runtime"
        );
        if typed
            && input.method.eq_ignore_ascii_case("PUT")
            && properties["type"].as_str().is_none_or(str::is_empty)
        {
            return Err(CloudError::invalid("properties.type is required.").with_code("BadRequest"));
        }
        Ok(())
    }

    fn saved(
        &self,
        _ctx: &RequestContext,
        resource: &str,
        body: &mut Value,
        previous: Option<&Value>,
    ) {
        // A rewritten trigger stays started or stopped.
        if let (true, Some(previous)) = (resource == "adf_trigger", previous) {
            body["properties"]["runtimeState"] = previous["properties"]["runtimeState"].clone();
        }
        // These resources have no provisioning state of their own.
        if resource != "factory" {
            if let Some(p) = body["properties"].as_object_mut() {
                p.remove("provisioningState");
            }
        }
    }

    fn action(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &mut Value,
        rest: &[&str],
        _input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if op == "ManagedVirtualNetworks_ListByFactory" {
            return Ok(OpOutput::json(json!({"value": []})));
        }
        let state = match op {
            "Triggers_Start" => "Started",
            "Triggers_Stop" => "Stopped",
            _ => return Err(CloudError::not_implemented(&ctx.service, op)),
        };
        // `rest` is only the verb when the trigger itself was found.
        if rest.len() != 1 {
            return Err(
                CloudError::not_found("The trigger was not found.").with_code("ResourceNotFound")
            );
        }
        body["properties"]["runtimeState"] = json!(state);
        Ok(OpOutput::json_status(200, Value::Null))
    }
}
