//! API keys and usage plans. Keys are checked on methods that require one; quotas and
//! throttling are not enforced, so they are rejected.

use crate::patch::{self, members, Kind};
use crate::{bad_request, conflict, not_found, scope, ApiGateway};
use mcle_cloud_aws::apigw::{KEYS_NS, PLANS_NS};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};

fn key_of(ctx: &RequestContext, id: &str) -> String {
    let (account, region) = scope(ctx);
    format!("{account}/{region}/{id}")
}

fn view(v: &Value, include_value: bool) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        if !include_value {
            o.remove("value");
        }
        o.remove("keys");
    }
    v
}

fn no_limits(b: &Map<String, Value>) -> Result<(), CloudError> {
    let throttled = b.get("throttle").is_some_and(|t| {
        t["rateLimit"].as_f64().is_some_and(|v| v > 0.0)
            || t["burstLimit"].as_f64().is_some_and(|v| v > 0.0)
    });
    let stage_throttled = b
        .get("apiStages")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|s| s["throttle"].is_object()));
    if throttled || stage_throttled || b.get("quota").is_some_and(Value::is_object) {
        return Err(bad_request(
            "MCLE does not support usage plan quotas or throttling",
        ));
    }
    Ok(())
}

impl ApiGateway {
    fn account_item(&self, ctx: &RequestContext, ns: &str, id: &str) -> Result<Value, CloudError> {
        self.host
            .state
            .get(ns, &ctx.sandbox, &key_of(ctx, id))
            .ok_or_else(|| {
                not_found(
                    if ns == KEYS_NS {
                        "API Key"
                    } else {
                        "Usage Plan"
                    },
                    id,
                )
            })
    }

    fn put_item(&self, ctx: &RequestContext, ns: &str, v: &Value) {
        let id = v["id"].as_str().unwrap_or_default();
        self.host
            .state
            .put(ns, &ctx.sandbox, &key_of(ctx, id), v.clone());
    }

    fn all(&self, ctx: &RequestContext, ns: &str) -> Vec<Value> {
        self.host
            .state
            .list(ns, &ctx.sandbox, &key_of(ctx, ""))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    pub(crate) fn api_key_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("apiKey").unwrap_or_default();
        let include = input.query("includeValue") == Some("true")
            || input.query("includeValues") == Some("true");
        Ok(match op {
            "CreateApiKey" => {
                let mut b = members(&input.body);
                if b.remove("stageKeys").is_some_and(|v| v != json!([])) {
                    return Err(bad_request("MCLE does not support stageKeys"));
                }
                b.remove("generateDistinctId");
                let value = match b
                    .get("value")
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                {
                    Some(v) if v.len() >= 20 => v.to_string(),
                    Some(_) => {
                        return Err(bad_request(
                            "API Key value should be at least 20 characters",
                        ))
                    }
                    None => self.host.ids.alnum(40),
                };
                if self
                    .all(ctx, KEYS_NS)
                    .iter()
                    .any(|k| k["value"] == value.as_str())
                {
                    return Err(conflict("API Key already exists"));
                }
                let now = self.now();
                b.insert("value".into(), json!(value));
                b.insert("id".into(), json!(self.id(10)));
                b.insert("createdDate".into(), json!(now));
                b.insert("lastUpdatedDate".into(), json!(now));
                b.entry("enabled").or_insert(json!(false));
                let v = Value::Object(b);
                self.put_item(ctx, KEYS_NS, &v);
                OpOutput::json_status(201, v)
            }
            "GetApiKey" => OpOutput::json(view(&self.account_item(ctx, KEYS_NS, id)?, include)),
            "GetApiKeys" => {
                let items: Vec<Value> = self
                    .all(ctx, KEYS_NS)
                    .iter()
                    .filter(|k| {
                        input
                            .query("name")
                            .is_none_or(|n| k["name"].as_str().is_some_and(|x| x.starts_with(n)))
                    })
                    .map(|k| view(k, include))
                    .collect();
                OpOutput::json(json!({ "item": items }))
            }
            "UpdateApiKey" => {
                let mut v = self.account_item(ctx, KEYS_NS, id)?;
                patch::apply(
                    &mut v,
                    &input.body,
                    &[
                        ("name", "name", Kind::Text),
                        ("description", "description", Kind::Text),
                        ("enabled", "enabled", Kind::Bool),
                        ("customerId", "customerId", Kind::Text),
                    ],
                )?;
                v["lastUpdatedDate"] = json!(self.now());
                self.put_item(ctx, KEYS_NS, &v);
                OpOutput::json(view(&v, false))
            }
            _ => {
                self.account_item(ctx, KEYS_NS, id)?;
                self.host
                    .state
                    .delete(KEYS_NS, &ctx.sandbox, &key_of(ctx, id));
                for mut plan in self.all(ctx, PLANS_NS) {
                    if let Some(keys) = plan["keys"].as_array_mut() {
                        keys.retain(|k| k != id);
                    }
                    self.put_item(ctx, PLANS_NS, &plan);
                }
                OpOutput::empty(202)
            }
        })
    }

    fn check_stages(&self, ctx: &RequestContext, plan: &Value) -> Result<(), CloudError> {
        for s in plan["apiStages"].as_array().into_iter().flatten() {
            let (api, stage) = (
                s["apiId"].as_str().unwrap_or_default(),
                s["stage"].as_str().unwrap_or_default(),
            );
            if self.load(ctx, api)?["stages"].get(stage).is_none() {
                return Err(not_found("Stage", stage));
            }
        }
        Ok(())
    }

    pub(crate) fn usage_plan_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("usagePlanId").unwrap_or_default();
        let key_id = input.param("keyId").unwrap_or_default();
        let key_view = |k: &Value| json!({"id": k["id"], "type": "API_KEY", "name": k["name"], "value": k["value"]});
        Ok(match op {
            "CreateUsagePlan" => {
                let mut b = members(&input.body);
                if b.get("name")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
                {
                    return Err(bad_request("Usage Plan name is required"));
                }
                no_limits(&b)?;
                b.insert("id".into(), json!(self.id(6)));
                let v = Value::Object(b);
                self.check_stages(ctx, &v)?;
                self.put_item(ctx, PLANS_NS, &v);
                OpOutput::json_status(201, v)
            }
            "GetUsagePlan" => OpOutput::json(view(&self.account_item(ctx, PLANS_NS, id)?, false)),
            "GetUsagePlans" => {
                let wanted = input.query("keyId");
                let items: Vec<Value> = self
                    .all(ctx, PLANS_NS)
                    .iter()
                    .filter(|p| {
                        wanted.is_none_or(|w| {
                            p["keys"]
                                .as_array()
                                .is_some_and(|k| k.iter().any(|k| k == w))
                        })
                    })
                    .map(|p| view(p, false))
                    .collect();
                OpOutput::json(json!({ "item": items }))
            }
            "UpdateUsagePlan" => {
                let mut v = self.account_item(ctx, PLANS_NS, id)?;
                for p in input.body["patchOperations"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let path = p["path"].as_str().unwrap_or_default();
                    if path != "/apiStages" {
                        patch::apply(
                            &mut v,
                            &json!({ "patchOperations": [p] }),
                            &[
                                ("name", "name", Kind::Text),
                                ("description", "description", Kind::Text),
                                ("productCode", "productCode", Kind::Text),
                            ],
                        )?;
                        continue;
                    }
                    let (api, stage) = p["value"]
                        .as_str()
                        .and_then(|v| v.split_once(':'))
                        .ok_or_else(|| bad_request("apiStages values are <apiId>:<stage>"))?;
                    let mut stages = v["apiStages"].as_array().cloned().unwrap_or_default();
                    stages.retain(|s| s["apiId"] != api || s["stage"] != stage);
                    if p["op"] == "add" {
                        stages.push(json!({"apiId": api, "stage": stage}));
                    }
                    v["apiStages"] = json!(stages);
                }
                self.check_stages(ctx, &v)?;
                self.put_item(ctx, PLANS_NS, &v);
                OpOutput::json(view(&v, false))
            }
            "DeleteUsagePlan" => {
                let v = self.account_item(ctx, PLANS_NS, id)?;
                if v["apiStages"].as_array().is_some_and(|a| !a.is_empty()) {
                    return Err(bad_request(
                        "Cannot delete usage plan, there are API stages associated with it",
                    ));
                }
                self.host
                    .state
                    .delete(PLANS_NS, &ctx.sandbox, &key_of(ctx, id));
                OpOutput::empty(202)
            }
            "CreateUsagePlanKey" => {
                let mut plan = self.account_item(ctx, PLANS_NS, id)?;
                let kid = input.body["keyId"].as_str().unwrap_or_default();
                if input.body["keyType"] != "API_KEY" {
                    return Err(bad_request("keyType must be API_KEY"));
                }
                let key = self.account_item(ctx, KEYS_NS, kid)?;
                let mut keys = plan["keys"].as_array().cloned().unwrap_or_default();
                if keys.iter().any(|k| k == kid) {
                    return Err(conflict("Usage Plan already has this key"));
                }
                keys.push(json!(kid));
                plan["keys"] = json!(keys);
                self.put_item(ctx, PLANS_NS, &plan);
                OpOutput::json_status(201, key_view(&key))
            }
            _ => {
                let mut plan = self.account_item(ctx, PLANS_NS, id)?;
                let mut keys = plan["keys"].as_array().cloned().unwrap_or_default();
                if op == "GetUsagePlanKeys" {
                    let items: Vec<Value> = keys
                        .iter()
                        .filter_map(Value::as_str)
                        .filter_map(|k| self.account_item(ctx, KEYS_NS, k).ok())
                        .map(|k| key_view(&k))
                        .collect();
                    return Ok(OpOutput::json(json!({ "item": items })));
                }
                if !keys.iter().any(|k| k == key_id) {
                    return Err(not_found("Usage Plan Key", key_id));
                }
                if op == "GetUsagePlanKey" {
                    OpOutput::json(key_view(&self.account_item(ctx, KEYS_NS, key_id)?))
                } else {
                    keys.retain(|k| k != key_id);
                    plan["keys"] = json!(keys);
                    self.put_item(ctx, PLANS_NS, &plan);
                    OpOutput::empty(202)
                }
            }
        })
    }
}
