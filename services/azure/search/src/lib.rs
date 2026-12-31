#![forbid(unsafe_code)]
//! AI Search services and their admin and query keys. The data plane is not served.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::records::{Records, Rules};
use mcle_cloud_azure::shaper::{arm_id, GENERIC_RESOURCE};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpInput, OpOutput, RequestContext, ServiceFacade, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;

const SERVICE: &str = "search_service";
const SKUS: [&str; 7] = [
    "free",
    "basic",
    "standard",
    "standard2",
    "standard3",
    "storage_optimized_l1",
    "storage_optimized_l2",
];

struct Search {
    host: Host,
    /// Keys by service id, apart from the records so that no read of a service returns them.
    keys: Store<Value>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Records::facade(
        host,
        adapter,
        &gen::MANIFEST,
        &gen::ROUTES,
        &gen::OPS,
        &gen::CRUD_RESOURCES,
        Box::new(Search {
            host: host.clone(),
            keys: Store::new(host.state.clone(), "azure-search-keys"),
        }),
    )
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidRequestContent")
}

impl Search {
    fn fresh(&self) -> Value {
        json!({
            "primaryKey": self.host.ids.hex(16),
            "secondaryKey": self.host.ids.hex(16),
            "queryKeys": [{"name": null, "key": self.host.ids.hex(16)}],
        })
    }

    fn name_available(&self, engine: &CrudEngine, ctx: &RequestContext, input: &OpInput) -> Value {
        let name = input.body["name"].as_str().unwrap_or_default();
        let taken = [SERVICE, GENERIC_RESOURCE].iter().any(|ty| {
            engine.list(&ctx.sandbox, ty, "/").iter().any(|r| {
                r.name.eq_ignore_ascii_case(name)
                    && r.id.contains("/microsoft.search/searchservices/")
            })
        });
        match taken {
            true => json!({"isNameAvailable": false, "reason": "AlreadyExists",
                           "message": "The specified name is already in use."}),
            false => json!({"isNameAvailable": true}),
        }
    }
}

impl Rules for Search {
    fn check(
        &self,
        _resource: &str,
        input: &OpInput,
        previous: Option<&Value>,
    ) -> Result<(), CloudError> {
        let name = input.path.rsplit('/').next().unwrap_or_default();
        let named = (2..=60).contains(&name.len())
            && !name.starts_with('-')
            && !name.ends_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !named {
            return Err(invalid(
                "A search service name is 2 to 60 lowercase letters, digits and dashes.",
            ));
        }
        let sku = &input.body["sku"]["name"];
        if !sku.is_null() && !sku.as_str().is_some_and(|s| SKUS.contains(&s)) {
            return Err(invalid(format!("Unknown SKU {sku}.")));
        }
        if let (Some(previous), Some(sku)) = (previous, sku.as_str()) {
            if previous["sku"]["name"] != sku {
                return Err(invalid("The SKU of a search service cannot be changed."));
            }
        }
        let properties = &input.body["properties"];
        let replicas = &properties["replicaCount"];
        if !replicas.is_null() && !replicas.as_u64().is_some_and(|n| (1..=12).contains(&n)) {
            return Err(invalid("replicaCount must be between 1 and 12."));
        }
        let partitions = &properties["partitionCount"];
        if !partitions.is_null()
            && !partitions
                .as_u64()
                .is_some_and(|n| [1, 2, 3, 4, 6, 12].contains(&n))
        {
            return Err(invalid("partitionCount must be 1, 2, 3, 4, 6 or 12."));
        }
        Ok(())
    }

    fn global(
        &self,
        engine: &CrudEngine,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<OpOutput, CloudError>> {
        (op == "Services_CheckNameAvailability")
            .then(|| Ok(OpOutput::json(self.name_available(engine, ctx, input))))
    }

    fn action(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &mut Value,
        rest: &[&str],
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let path = arm_id(&input.path);
        // The key store is named by the service, whatever case the request used.
        let id = body["id"].as_str().unwrap_or(&path).to_ascii_lowercase();
        let mut keys = self.keys.get(sb, &id).unwrap_or_else(|| self.fresh());
        let argument = rest.get(1).copied().unwrap_or_default();
        let admin =
            |k: &Value| json!({"primaryKey": k["primaryKey"], "secondaryKey": k["secondaryKey"]});
        let out = match op {
            "AdminKeys_Get" => admin(&keys),
            "AdminKeys_Regenerate" => {
                let field = match argument.to_ascii_lowercase().as_str() {
                    "primary" => "primaryKey",
                    "secondary" => "secondaryKey",
                    _ => return Err(invalid("keyKind must be primary or secondary.")),
                };
                keys[field] = json!(self.host.ids.hex(16));
                admin(&keys)
            }
            "QueryKeys_ListBySearchService" => json!({"value": keys["queryKeys"]}),
            "QueryKeys_Create" => {
                let key = json!({"name": argument, "key": self.host.ids.hex(16)});
                if let Some(list) = keys["queryKeys"].as_array_mut() {
                    if list.len() >= 50 {
                        return Err(invalid("A service has at most 50 query keys."));
                    }
                    list.push(key.clone());
                }
                key
            }
            "QueryKeys_Delete" => {
                let list = keys["queryKeys"].as_array_mut();
                let before = list.as_ref().map_or(0, |l| l.len());
                let after = list.map_or(0, |l| {
                    l.retain(|k| k["key"] != argument);
                    l.len()
                });
                if before == after {
                    return Err(
                        CloudError::not_found("The query key was not found.").with_code("NotFound")
                    );
                }
                Value::Null
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, op)),
        };
        self.keys.put(sb, &id, &keys)?;
        Ok(OpOutput::json(out))
    }

    fn saved(
        &self,
        ctx: &RequestContext,
        _resource: &str,
        body: &mut Value,
        previous: Option<&Value>,
    ) {
        // A new service does not inherit the keys of a deleted namesake.
        if previous.is_none() {
            let id = body["id"].as_str().unwrap_or_default().to_ascii_lowercase();
            self.keys.delete(&ctx.sandbox, &id);
        }
        body["properties"]["provisioningState"] = json!("succeeded");
    }
}
