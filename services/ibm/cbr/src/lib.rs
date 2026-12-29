#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::access::{self, all, not_found};
use mcle_cloud_ibm::cbr::{valid_address, RULE, ZONE};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const BASE: &str = "https://cbr.cloud.ibm.com";
const ZONE_LIMIT: usize = 500;
const RULE_LIMIT: usize = 1000;

pub struct Cbr {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Cbr { host: host.clone() })
}

fn bad(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code("bad_request")
}

fn crn(account: &str, kind: &str, id: &str) -> String {
    format!("crn:v1:bluemix:public:context-based-restrictions:global:a/{account}::{kind}:{id}")
}

fn with_etag(doc: Value, status: u16) -> OpOutput {
    let etag = doc["etag"].as_str().unwrap_or_default().to_string();
    let mut body = doc;
    if let Some(o) = body.as_object_mut() {
        o.remove("etag");
    }
    OpOutput::json_status(status, body).with_header("etag", etag)
}

fn strip_etag(mut doc: Value) -> Value {
    if let Some(o) = doc.as_object_mut() {
        o.remove("etag");
    }
    doc
}

fn header<'a>(input: &'a OpInput, name: &str) -> Option<&'a str> {
    input
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

impl Cbr {
    fn etag(&self) -> String {
        format!("W/\"{}\"", self.host.ids.alnum(32).to_ascii_lowercase())
    }

    fn id(&self) -> String {
        self.host.ids.uuid().simple().to_string()
    }

    fn check_if_match(input: &OpInput, current: &Value) -> Result<(), CloudError> {
        match header(input, "if-match") {
            None => Err(bad("The If-Match header is required.")),
            Some("*") => Ok(()),
            Some(m) if Some(m) == current["etag"].as_str() => Ok(()),
            Some(_) => Err(CloudError::new(
                ErrorKind::Conflict,
                "The If-Match value does not match the current ETag.",
            )
            .with_code("precondition_failed")
            .with_status(412)),
        }
    }

    fn validate_zone(body: &Value) -> Result<(), CloudError> {
        if body["name"].as_str().is_none_or(str::is_empty) {
            return Err(bad("The zone name is required."));
        }
        if body["account_id"].as_str().is_none_or(str::is_empty) {
            return Err(bad("The zone account_id is required."));
        }
        let addresses = body["addresses"].as_array().cloned().unwrap_or_default();
        if addresses.is_empty() {
            return Err(bad("A zone needs at least one address."));
        }
        let excluded = body["excluded"].as_array().cloned().unwrap_or_default();
        for a in addresses.iter().chain(excluded.iter()) {
            let kind = a["type"].as_str().unwrap_or_default();
            let value = a["value"].as_str().unwrap_or_default();
            let ok = if kind == "serviceRef" {
                a["ref"].is_object()
            } else {
                valid_address(kind, value)
            };
            if !ok {
                return Err(bad(format!(
                    "The address '{value}' of type '{kind}' is not valid."
                )));
            }
        }
        Ok(())
    }

    fn zone_doc(
        &self,
        ctx: &RequestContext,
        id: &str,
        body: &Value,
        prev: Option<&Value>,
    ) -> Value {
        let now = access::now(&self.host);
        let account = body["account_id"].as_str().unwrap_or_default();
        let len = |k: &str| body[k].as_array().map_or(0, Vec::len);
        json!({
            "id": id,
            "crn": crn(account, "zone", id),
            "name": body["name"],
            "account_id": account,
            "description": body.get("description").cloned().unwrap_or(json!("")),
            "addresses": body["addresses"],
            "excluded": body.get("excluded").cloned().unwrap_or(json!([])),
            "address_count": len("addresses"),
            "excluded_count": len("excluded"),
            "href": format!("{BASE}/v1/zones/{id}"),
            "created_at": prev.map_or(json!(now), |p| p["created_at"].clone()),
            "created_by_id": prev.map_or(json!(ctx.principal.id), |p| p["created_by_id"].clone()),
            "last_modified_at": now,
            "last_modified_by_id": ctx.principal.id,
            "etag": self.etag(),
        })
    }

    fn validate_rule(&self, ctx: &RequestContext, body: &Value) -> Result<(), CloudError> {
        let resources = body["resources"].as_array().cloned().unwrap_or_default();
        if resources.is_empty() {
            return Err(bad("A rule needs at least one resource."));
        }
        for r in &resources {
            let has_account = r["attributes"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|a| a["name"] == "accountId");
            if !has_account {
                return Err(bad("Each rule resource needs an accountId attribute."));
            }
        }
        if let Some(m) = body["enforcement_mode"].as_str() {
            if !matches!(m, "enabled" | "disabled" | "report") {
                return Err(bad(format!("The enforcement mode '{m}' is not valid.")));
            }
        }
        for c in body["contexts"].as_array().into_iter().flatten() {
            for a in c["attributes"].as_array().into_iter().flatten() {
                if a["name"] != "networkZoneId" {
                    continue;
                }
                for id in a["value"].as_str().unwrap_or_default().split(',') {
                    if access::get(&self.host, &ctx.sandbox, ZONE, id.trim()).is_none() {
                        return Err(bad(format!("The zone '{}' does not exist.", id.trim())));
                    }
                }
            }
        }
        Ok(())
    }

    fn rule_doc(
        &self,
        ctx: &RequestContext,
        id: &str,
        body: &Value,
        prev: Option<&Value>,
    ) -> Value {
        let now = access::now(&self.host);
        let account = body["resources"][0]["attributes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["name"] == "accountId")
            .and_then(|a| a["value"].as_str())
            .unwrap_or_default();
        let mut doc = json!({
            "id": id,
            "crn": crn(account, "rule", id),
            "description": body.get("description").cloned().unwrap_or(json!("")),
            "contexts": body.get("contexts").cloned().unwrap_or(json!([])),
            "resources": body["resources"],
            "enforcement_mode": body.get("enforcement_mode").cloned().unwrap_or(json!("enabled")),
            "href": format!("{BASE}/v1/rules/{id}"),
            "created_at": prev.map_or(json!(now), |p| p["created_at"].clone()),
            "created_by_id": prev.map_or(json!(ctx.principal.id), |p| p["created_by_id"].clone()),
            "last_modified_at": now,
            "last_modified_by_id": ctx.principal.id,
            "etag": self.etag(),
        });
        if let Some(ops) = body.get("operations").filter(|o| !o.is_null()) {
            doc["operations"] = ops.clone();
        }
        doc
    }

    fn rule_account(rule: &Value) -> Option<&str> {
        rule["resources"]
            .as_array()?
            .iter()
            .flat_map(|r| r["attributes"].as_array().into_iter().flatten())
            .find(|a| a["name"] == "accountId")
            .and_then(|a| a["value"].as_str())
    }

    fn rule_attr<'a>(rule: &'a Value, name: &str) -> Vec<&'a str> {
        rule["resources"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|r| r["attributes"].as_array().into_iter().flatten())
            .filter(|a| a["name"] == name)
            .filter_map(|a| a["value"].as_str())
            .collect()
    }

    fn rule_zones(rule: &Value) -> Vec<String> {
        rule["contexts"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|c| c["attributes"].as_array().into_iter().flatten())
            .filter(|a| a["name"] == "networkZoneId")
            .filter_map(|a| a["value"].as_str())
            .flat_map(|v| v.split(',').map(|x| x.trim().to_string()))
            .collect()
    }

    fn require_account(input: &OpInput) -> Result<String, CloudError> {
        input
            .query("account_id")
            .filter(|a| !a.is_empty())
            .map(str::to_string)
            .ok_or_else(|| bad("The account_id query parameter is required."))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Cbr {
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
        use gen::op::*;
        let (host, sb) = (&self.host, &ctx.sandbox);
        let zone_id = input.param("zone_id").unwrap_or_default().to_string();
        let rule_id = input.param("rule_id").unwrap_or_default().to_string();
        match op {
            CREATE_ZONE => {
                Self::validate_zone(&input.body)?;
                let account = input.body["account_id"].as_str().unwrap_or_default();
                let zones = all(host, sb, ZONE);
                if zones
                    .iter()
                    .any(|z| z["account_id"] == account && z["name"] == input.body["name"])
                {
                    return Err(CloudError::new(
                        ErrorKind::Conflict,
                        "A zone with this name already exists in the account.",
                    )
                    .with_code("conflict"));
                }
                if zones.len() >= ZONE_LIMIT {
                    return Err(bad("The zone limit for the account has been reached."));
                }
                let id = self.id();
                let doc = self.zone_doc(ctx, &id, &input.body, None);
                access::put(host, sb, ZONE, &id, &doc)?;
                Ok(with_etag(doc, 201))
            }
            GET_ZONE => access::get(host, sb, ZONE, &zone_id)
                .map(|z| with_etag(z, 200))
                .ok_or_else(|| not_found("Zone", &zone_id)),
            REPLACE_ZONE => {
                let current = access::get(host, sb, ZONE, &zone_id)
                    .ok_or_else(|| not_found("Zone", &zone_id))?;
                Self::check_if_match(&input, &current)?;
                Self::validate_zone(&input.body)?;
                let doc = self.zone_doc(ctx, &zone_id, &input.body, Some(&current));
                access::put(host, sb, ZONE, &zone_id, &doc)?;
                Ok(with_etag(doc, 200))
            }
            DELETE_ZONE => {
                if access::get(host, sb, ZONE, &zone_id).is_none() {
                    return Err(not_found("Zone", &zone_id));
                }
                if all(host, sb, RULE)
                    .iter()
                    .any(|r| Self::rule_zones(r).contains(&zone_id))
                {
                    return Err(CloudError::new(
                        ErrorKind::Conflict,
                        format!("The zone '{zone_id}' is referenced by a rule."),
                    )
                    .with_code("conflict"));
                }
                access::delete(host, sb, ZONE, &zone_id);
                Ok(OpOutput::json_status(204, Value::Null))
            }
            LIST_ZONES => {
                let account = Self::require_account(&input)?;
                let name = input.query("name");
                let mut zones: Vec<Value> = all(host, sb, ZONE)
                    .into_iter()
                    .filter(|z| z["account_id"] == account.as_str())
                    .filter(|z| name.is_none_or(|n| z["name"] == n))
                    .map(|z| {
                        let mut s = strip_etag(z);
                        let preview: Vec<Value> = s["addresses"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .take(3)
                            .cloned()
                            .collect();
                        if let Some(o) = s.as_object_mut() {
                            o.remove("addresses");
                            o.remove("excluded");
                            o.remove("account_id");
                        }
                        s["addresses_preview"] = json!(preview);
                        s
                    })
                    .collect();
                zones.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
                Ok(OpOutput::json(
                    json!({"count": zones.len(), "zones": zones}),
                ))
            }
            CREATE_RULE => {
                self.validate_rule(ctx, &input.body)?;
                if all(host, sb, RULE).len() >= RULE_LIMIT {
                    return Err(bad("The rule limit for the account has been reached."));
                }
                let id = self.id();
                let doc = self.rule_doc(ctx, &id, &input.body, None);
                access::put(host, sb, RULE, &id, &doc)?;
                Ok(with_etag(doc, 201))
            }
            GET_RULE => access::get(host, sb, RULE, &rule_id)
                .map(|r| with_etag(r, 200))
                .ok_or_else(|| not_found("Rule", &rule_id)),
            REPLACE_RULE => {
                let current = access::get(host, sb, RULE, &rule_id)
                    .ok_or_else(|| not_found("Rule", &rule_id))?;
                Self::check_if_match(&input, &current)?;
                self.validate_rule(ctx, &input.body)?;
                let doc = self.rule_doc(ctx, &rule_id, &input.body, Some(&current));
                access::put(host, sb, RULE, &rule_id, &doc)?;
                Ok(with_etag(doc, 200))
            }
            DELETE_RULE => access::delete(host, sb, RULE, &rule_id)
                .map(|_| OpOutput::json_status(204, Value::Null))
                .ok_or_else(|| not_found("Rule", &rule_id)),
            LIST_RULES => {
                let account = Self::require_account(&input)?;
                let filters = [
                    ("service_name", "serviceName"),
                    ("service_instance", "serviceInstance"),
                    ("resource_type", "resourceType"),
                    ("resource", "resource"),
                    ("region", "region"),
                ];
                let rules: Vec<Value> = all(host, sb, RULE)
                    .into_iter()
                    .filter(|r| Self::rule_account(r) == Some(account.as_str()))
                    .filter(|r| {
                        filters.iter().all(|(q, a)| {
                            input
                                .query(q)
                                .is_none_or(|v| Self::rule_attr(r, a).contains(&v))
                        })
                    })
                    .filter(|r| {
                        input
                            .query("zone_id")
                            .is_none_or(|z| Self::rule_zones(r).iter().any(|x| x == z))
                    })
                    .filter(|r| {
                        input
                            .query("enforcement_mode")
                            .is_none_or(|m| r["enforcement_mode"] == m)
                    })
                    .map(strip_etag)
                    .collect();
                Ok(OpOutput::json(
                    json!({"count": rules.len(), "rules": rules}),
                ))
            }
            GET_ACCOUNT_SETTINGS => {
                let account = input.param("account_id").unwrap_or_default();
                let zones = all(host, sb, ZONE)
                    .iter()
                    .filter(|z| z["account_id"] == account)
                    .count();
                let rules = all(host, sb, RULE)
                    .iter()
                    .filter(|r| Self::rule_account(r) == Some(account))
                    .count();
                let created = access::now(host);
                Ok(OpOutput::json(json!({
                    "id": account,
                    "crn": format!("crn:v1:bluemix:public:context-based-restrictions:global:a/{account}:::"),
                    "rule_count_limit": RULE_LIMIT,
                    "zone_count_limit": ZONE_LIMIT,
                    "tags_rule_count_limit": 100,
                    "current_rule_count": rules,
                    "current_zone_count": zones,
                    "current_tags_rule_count": 0,
                    "href": format!("{BASE}/v1/account_settings/{account}"),
                    "created_at": created,
                    "created_by_id": "IBMid-mcle",
                    "last_modified_at": created,
                    "last_modified_by_id": "IBMid-mcle",
                })))
            }
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }
}
