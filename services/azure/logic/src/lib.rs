#![forbid(unsafe_code)]
//! Logic Apps workflows: definitions and whether they are enabled. Nothing runs.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::records::{Records, Rules};
use mcle_sdk::{CloudAdapter, CloudError, Host, OpInput, OpOutput, RequestContext, ServiceFacade};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

struct Logic {
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Records::facade(
        host,
        adapter,
        &gen::MANIFEST,
        &gen::ROUTES,
        &gen::OPS,
        &gen::CRUD_RESOURCES,
        Box::new(Logic { host: host.clone() }),
    )
}

impl Rules for Logic {
    fn check(
        &self,
        _resource: &str,
        input: &OpInput,
        _previous: Option<&Value>,
    ) -> Result<(), CloudError> {
        let definition = &input.body["properties"]["definition"];
        if input.method.eq_ignore_ascii_case("PUT") && !definition.is_object() {
            return Err(
                CloudError::invalid("The request must include a workflow definition.")
                    .with_code("InvalidRequestContent"),
            );
        }
        Ok(())
    }

    fn saved(
        &self,
        _ctx: &RequestContext,
        _resource: &str,
        body: &mut Value,
        previous: Option<&Value>,
    ) {
        let now = self.host.clock.now().unix_timestamp();
        let now = time::OffsetDateTime::from_unix_timestamp(now)
            .ok()
            .and_then(|t| t.format(&Rfc3339).ok())
            .unwrap_or_default();
        let created = previous.map(|p| p["properties"]["createdTime"].clone());
        body["properties"]["createdTime"] = created.unwrap_or_else(|| json!(now));
        body["properties"]["changedTime"] = json!(now);
        body["properties"]["version"] = json!(self.host.ids.hex(16));
        // As the service does, leave out null members of a definition.
        if let Some(definition) = body["properties"]["definition"].as_object_mut() {
            definition.retain(|_, v| !v.is_null());
        }
        // Clients read these without checking that they are there.
        if body["properties"]["parameters"].is_null() {
            body["properties"]["parameters"] = json!({});
        }
        let location = body["location"].as_str().unwrap_or_default();
        let endpoint = format!(
            "https://prod-00.{location}.logic.azure.com:443/workflows/{}",
            body["properties"]["version"].as_str().unwrap_or_default()
        );
        let addresses = json!({"outgoingIpAddresses": [], "accessEndpointIpAddresses": []});
        body["properties"]["accessEndpoint"] = previous
            .map(|p| p["properties"]["accessEndpoint"].clone())
            .unwrap_or_else(|| json!(endpoint));
        body["properties"]["endpointsConfiguration"] =
            json!({"workflow": addresses.clone(), "connector": addresses});
    }

    fn action(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &mut Value,
        _rest: &[&str],
        _input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let state = match op {
            "Workflows_Enable" => "Enabled",
            "Workflows_Disable" => "Disabled",
            _ => return Err(CloudError::not_implemented(&ctx.service, op)),
        };
        body["properties"]["state"] = json!(state);
        Ok(OpOutput::json_status(200, Value::Null))
    }
}
