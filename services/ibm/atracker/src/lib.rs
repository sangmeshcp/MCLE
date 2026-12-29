#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::records::{self, conflict, Kind, Records};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

static TARGET: Kind = Kind::new("atracker.target", "Target");
static ROUTE: Kind = Kind::new("atracker.route", "Route");
static SETTINGS: Kind = Kind::new("atracker.settings", "Settings");

/// Target types and the endpoint field each one configures.
const TARGET_TYPES: [(&str, &str, &[&str]); 4] = [
    (
        "cloud_object_storage",
        "cos_endpoint",
        &["endpoint", "target_crn", "bucket"],
    ),
    (
        "event_streams",
        "eventstreams_endpoint",
        &["target_crn", "brokers", "topic"],
    ),
    ("cloud_logs", "cloudlogs_endpoint", &["target_crn"]),
    ("app_config", "appconfig_endpoint", &["target_crn"]),
];

/// Endpoint fields the API accepts but never returns.
const SECRETS: [&str; 2] = ["api_key", "password"];

pub struct Atracker {
    records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Atracker {
        records: Records::new(host),
    })
}

fn bad(msg: impl Into<String>) -> CloudError {
    records::invalid(msg).with_code("bad_request")
}

fn not_found(what: &str, id: &str) -> CloudError {
    mcle_cloud_ibm::access::not_found(what, id).with_code("not_found")
}

fn valid_name(n: &str) -> bool {
    (1..=1000).contains(&n.len())
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || " -._".contains(c))
}

impl Atracker {
    /// The target body from a create or replace request.
    fn target_body(&self, body: &Value, existing: Option<&Value>) -> Result<Value, CloudError> {
        let name = body["name"]
            .as_str()
            .filter(|n| valid_name(n))
            .ok_or_else(|| bad("name is invalid"))?;
        let ty = match existing {
            Some(e) => e["target_type"].as_str().unwrap_or_default(),
            None => body["target_type"].as_str().unwrap_or_default(),
        };
        let (_, field, required) = TARGET_TYPES.iter().find(|t| t.0 == ty).ok_or_else(|| {
            bad("target_type must be cloud_object_storage, event_streams, cloud_logs or app_config")
        })?;
        let mut endpoint = match body.get(*field) {
            Some(e) if e.is_object() => e.clone(),
            _ => existing
                .map(|e| e[*field].clone())
                .ok_or_else(|| bad(format!("{field} is required")))?,
        };
        for f in *required {
            if endpoint.get(*f).is_none_or(Value::is_null) {
                return Err(bad(format!("{field}.{f} is required")));
            }
        }
        if !endpoint["target_crn"]
            .as_str()
            .is_some_and(|c| c.starts_with("crn:"))
        {
            return Err(bad(format!("{field}.target_crn must be a CRN")));
        }
        if let Some(m) = endpoint.as_object_mut() {
            for s in SECRETS {
                m.remove(s);
            }
            if ty == "cloud_object_storage" || ty == "event_streams" {
                m.entry("service_to_service_enabled")
                    .or_insert(json!(false));
            }
        }
        let mut out = json!({"name": name, "target_type": ty});
        out[*field] = endpoint;
        Ok(out)
    }

    fn create_target(
        &self,
        ctx: &RequestContext,
        region: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let mut t = self.target_body(body, None)?;
        let name = t["name"].clone();
        if self
            .records
            .all(ctx, &TARGET)
            .iter()
            .any(|o| o["name"] == name)
        {
            return Err(conflict(format!("A target named {name} already exists"))
                .with_code("target_conflict"));
        }
        let id = self.records.uuid();
        let now = self.records.now();
        let target_region = body["region"].as_str().unwrap_or(region);
        t["id"] = json!(id);
        t["crn"] = json!(records::crn(
            ctx,
            "atracker",
            target_region,
            "",
            "target",
            &id
        ));
        t["region"] = json!(target_region);
        t["write_status"] = json!({"status": "success"});
        t["managed_by"] = json!("account");
        t["created_at"] = json!(now);
        t["updated_at"] = json!(now);
        t["api_version"] = json!(2);
        self.records.create(ctx, &TARGET, &id, t.clone())?;
        Ok(OpOutput::json_status(201, t))
    }

    fn settings(&self, ctx: &RequestContext, region: &str) -> Value {
        self.records
            .find(ctx, &SETTINGS, "account")
            .unwrap_or_else(|| {
                json!({"default_targets": [], "permitted_target_regions": [],
                    "metadata_region_primary": region, "private_api_endpoint_only": false,
                    "api_version": 2})
            })
    }

    fn route_body(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = body["name"]
            .as_str()
            .filter(|n| valid_name(n))
            .ok_or_else(|| bad("name is invalid"))?;
        let rules = body["rules"]
            .as_array()
            .filter(|r| !r.is_empty())
            .ok_or_else(|| bad("rules is required"))?;
        for rule in rules {
            let ids = rule["target_ids"]
                .as_array()
                .filter(|t| !t.is_empty())
                .ok_or_else(|| bad("rules.target_ids is required"))?;
            for id in ids {
                let id = id.as_str().unwrap_or_default();
                self.records.find(ctx, &TARGET, id).ok_or_else(|| {
                    bad(format!("target {id} does not exist")).with_code("target_not_found")
                })?;
            }
            if rule["locations"].as_array().is_none_or(Vec::is_empty) {
                return Err(bad("rules.locations is required"));
            }
        }
        Ok(json!({"name": name, "rules": rules}))
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        op: &str,
    ) -> Result<OpOutput, CloudError> {
        let region = records::region(ctx, input);
        let id = input.param("id").unwrap_or_default().to_string();
        let body = &input.body;
        match op {
            "create_target" => self.create_target(ctx, &region, body),
            "list_targets" => Ok(OpOutput::json(
                json!({"targets": self.records.all(ctx, &TARGET)}),
            )),
            "get_target" => Ok(OpOutput::json(
                self.records
                    .get(ctx, &TARGET, &id)
                    .map_err(|_| not_found("Target", &id))?,
            )),
            "replace_target" => {
                let cur = self
                    .records
                    .get(ctx, &TARGET, &id)
                    .map_err(|_| not_found("Target", &id))?;
                let new = self.target_body(body, Some(&cur))?;
                let now = self.records.now();
                let (t, ()) = self.records.modify(ctx, &TARGET, &id, |t| {
                    for (k, v) in new.as_object().into_iter().flatten() {
                        t[k.as_str()] = v.clone();
                    }
                    t["updated_at"] = json!(now);
                    Ok(())
                })?;
                Ok(OpOutput::json(t))
            }
            "delete_target" => {
                self.records
                    .get(ctx, &TARGET, &id)
                    .map_err(|_| not_found("Target", &id))?;
                let used = self.records.all(ctx, &ROUTE).iter().any(|r| {
                    r["rules"].as_array().into_iter().flatten().any(|x| {
                        x["target_ids"]
                            .as_array()
                            .is_some_and(|t| t.iter().any(|t| t == id.as_str()))
                    })
                });
                if used {
                    return Err(conflict(format!("Target {id} is used by a route"))
                        .with_code("target_in_use"));
                }
                self.records.delete(ctx, &TARGET, &id)?;
                Ok(OpOutput::empty(204))
            }
            "create_route" => {
                let mut r = self.route_body(ctx, body)?;
                if self
                    .records
                    .all(ctx, &ROUTE)
                    .iter()
                    .any(|o| o["name"] == r["name"])
                {
                    return Err(conflict("A route with this name already exists")
                        .with_code("route_conflict"));
                }
                let id = self.records.uuid();
                let now = self.records.now();
                r["id"] = json!(id);
                r["crn"] = json!(records::crn(ctx, "atracker", "global", "", "route", &id));
                r["version"] = json!(0);
                r["managed_by"] = json!("account");
                r["created_at"] = json!(now);
                r["updated_at"] = json!(now);
                r["api_version"] = json!(2);
                self.records.create(ctx, &ROUTE, &id, r.clone())?;
                Ok(OpOutput::json_status(201, r))
            }
            "list_routes" => Ok(OpOutput::json(
                json!({"routes": self.records.all(ctx, &ROUTE)}),
            )),
            "get_route" => Ok(OpOutput::json(
                self.records
                    .get(ctx, &ROUTE, &id)
                    .map_err(|_| not_found("Route", &id))?,
            )),
            "replace_route" => {
                self.records
                    .get(ctx, &ROUTE, &id)
                    .map_err(|_| not_found("Route", &id))?;
                let new = self.route_body(ctx, body)?;
                let now = self.records.now();
                let (r, ()) = self.records.modify(ctx, &ROUTE, &id, |r| {
                    r["name"] = new["name"].clone();
                    r["rules"] = new["rules"].clone();
                    r["version"] = json!(r["version"].as_u64().unwrap_or(0) + 1);
                    r["updated_at"] = json!(now);
                    Ok(())
                })?;
                Ok(OpOutput::json(r))
            }
            "delete_route" => {
                self.records
                    .delete(ctx, &ROUTE, &id)
                    .map_err(|_| not_found("Route", &id))?;
                Ok(OpOutput::empty(204))
            }
            "get_settings" => Ok(OpOutput::json(self.settings(ctx, &region))),
            "put_settings" => {
                let mut s = self.settings(ctx, &region);
                let primary = body["metadata_region_primary"]
                    .as_str()
                    .filter(|r| !r.is_empty())
                    .ok_or_else(|| bad("metadata_region_primary is required"))?;
                if body["private_api_endpoint_only"].as_bool().is_none() {
                    return Err(bad("private_api_endpoint_only is required"));
                }
                for id in body["default_targets"].as_array().into_iter().flatten() {
                    let id = id.as_str().unwrap_or_default();
                    self.records.find(ctx, &TARGET, id).ok_or_else(|| {
                        bad(format!("target {id} does not exist")).with_code("target_not_found")
                    })?;
                }
                for k in [
                    "default_targets",
                    "permitted_target_regions",
                    "metadata_region_backup",
                    "private_api_endpoint_only",
                ] {
                    if let Some(v) = body.get(k).filter(|v| !v.is_null()) {
                        s[k] = v.clone();
                    }
                }
                s["metadata_region_primary"] = json!(primary);
                s["updated_at"] = json!(self.records.now());
                self.records.put(ctx, &SETTINGS, "account", &s)?;
                Ok(OpOutput::json(s))
            }
            _ => Err(CloudError::not_implemented("atracker", op)),
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Atracker {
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
        self.handle(ctx, &input, meta.name)
    }
}
