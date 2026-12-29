#![forbid(unsafe_code)]
//! Synapse workspaces, pools and firewall rules as records. Nothing runs.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::records::{Records, Rules};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpInput, OpOutput, RequestContext, ServiceFacade, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;

struct Synapse {
    host: Host,
    /// Whether the managed identity has SQL control, by workspace id.
    sql_control: Store<Value>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Records::facade(
        host,
        adapter,
        &gen::MANIFEST,
        &gen::ROUTES,
        &gen::OPS,
        &gen::CRUD_RESOURCES,
        Box::new(Synapse {
            host: host.clone(),
            sql_control: Store::new(host.state.clone(), "azure-synapse-sql-control"),
        }),
    )
}

impl Rules for Synapse {
    fn created(&self, resource: &str) -> u16 {
        match resource {
            "sql_pool" | "big_data_pool" => 200,
            _ => 201,
        }
    }

    fn check(
        &self,
        resource: &str,
        input: &OpInput,
        _previous: Option<&Value>,
    ) -> Result<(), CloudError> {
        let properties = &input.body["properties"];
        let missing = resource == "synapse_firewall_rule"
            && ["startIpAddress", "endIpAddress"].iter().any(|k| {
                properties[*k]
                    .as_str()
                    .and_then(|a| a.parse::<std::net::Ipv4Addr>().ok())
                    .is_none()
            });
        if missing {
            return Err(CloudError::invalid(
                "startIpAddress and endIpAddress must be IPv4 addresses.",
            )
            .with_code("InvalidFirewallRule"));
        }
        Ok(())
    }

    fn saved(
        &self,
        ctx: &RequestContext,
        resource: &str,
        body: &mut Value,
        previous: Option<&Value>,
    ) {
        let name = body["name"].as_str().unwrap_or_default().to_string();
        let kept = |field: &str| previous.map(|p| p["properties"][field].clone());
        match resource {
            "synapse_workspace" => {
                if previous.is_none() {
                    self.sql_control
                        .delete(&ctx.sandbox, &name.to_ascii_lowercase());
                }
                body["properties"]["connectivityEndpoints"] = json!({
                    "web": format!("https://web.azuresynapse.net?workspace={name}"),
                    "dev": format!("https://{name}.dev.azuresynapse.net"),
                    "sql": format!("{name}.sql.azuresynapse.net"),
                    "sqlOnDemand": format!("{name}-ondemand.sql.azuresynapse.net"),
                });
                body["properties"]["workspaceUID"] =
                    kept("workspaceUID").unwrap_or_else(|| json!(self.host.ids.uuid().to_string()));
                if let Some(p) = body["properties"].as_object_mut() {
                    p.remove("sqlAdministratorLoginPassword");
                }
            }
            // A rewritten pool stays paused or online.
            "sql_pool" => {
                if let Some(status) = kept("status") {
                    body["properties"]["status"] = status;
                }
            }
            _ => {}
        }
    }

    fn action(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &mut Value,
        rest: &[&str],
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if op.starts_with("WorkspaceManagedIdentitySqlControlSettings_") {
            let name = body["name"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let mut state = self
                .sql_control
                .get(&ctx.sandbox, &name)
                .unwrap_or_else(|| json!("Disabled"));
            if op.ends_with("_CreateOrUpdate") {
                let grant = &input.body["properties"]["grantSqlControlToManagedIdentity"];
                state = grant["desiredState"].clone();
                if state != "Enabled" && state != "Disabled" {
                    return Err(
                        CloudError::invalid("desiredState must be Enabled or Disabled.")
                            .with_code("BadRequest"),
                    );
                }
                self.sql_control.put(&ctx.sandbox, &name, &state)?;
            }
            let id = body["id"].as_str().unwrap_or_default();
            return Ok(OpOutput::json(json!({
                "id": format!("{id}/managedIdentitySqlControlSettings/default"),
                "name": "default",
                "type": "Microsoft.Synapse/workspaces/managedIdentitySqlControlSettings",
                "properties": {"grantSqlControlToManagedIdentity":
                    {"desiredState": state, "actualState": state}},
            })));
        }
        // Settings a pool always has, at their defaults.
        let fixed = match op {
            "SqlPoolTransparentDataEncryptions_Get" => Some((
                "transparentDataEncryption/current",
                json!({"status": "Disabled"}),
            )),
            "SqlPoolGeoBackupPolicies_Get" => {
                Some(("geoBackupPolicies/Default", json!({"state": "Enabled"})))
            }
            _ => None,
        };
        if let Some((path, properties)) = fixed {
            let id = body["id"].as_str().unwrap_or_default();
            let (kind, name) = path.split_once('/').unwrap_or((path, ""));
            return Ok(OpOutput::json(json!({
                "id": format!("{id}/{path}"),
                "name": name,
                "type": format!("Microsoft.Synapse/workspaces/sqlPools/{kind}"),
                "properties": properties,
            })));
        }
        let state = match op {
            "SqlPools_Pause" => "Paused",
            "SqlPools_Resume" => "Online",
            _ => return Err(CloudError::not_implemented(&ctx.service, op)),
        };
        if rest.len() != 1 {
            return Err(
                CloudError::not_found("The SQL pool was not found.").with_code("ResourceNotFound")
            );
        }
        body["properties"]["status"] = json!(state);
        Ok(OpOutput::json_status(200, body.clone()))
    }
}
