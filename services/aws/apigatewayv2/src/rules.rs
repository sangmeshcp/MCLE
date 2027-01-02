//! Routing rules of custom domain names. Like the domain names they belong to, these are
//! records: requests are not routed by them.

use crate::{bad_request, conflict, members, not_found, scope, ApiGatewayV2};
use mcle_cloud_aws::apigw::NS;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};

fn conditions(v: &Value) -> Result<(), CloudError> {
    let list = v
        .as_array()
        .ok_or_else(|| bad_request("Conditions is required"))?;
    if list.len() > 2 {
        return Err(bad_request("A routing rule has at most two conditions"));
    }
    for c in list {
        let paths = c["matchBasePaths"]["anyOf"].as_array();
        let headers = c["matchHeaders"]["anyOf"].as_array();
        let ok = match (paths, headers) {
            (Some(p), None) => !p.is_empty() && p.iter().all(Value::is_string),
            (None, Some(h)) => {
                !h.is_empty()
                    && h.iter()
                        .all(|h| h["header"].is_string() && h["valueGlob"].is_string())
            }
            _ => false,
        };
        if !ok {
            return Err(bad_request(
                "Each condition matches either base paths or headers",
            ));
        }
    }
    Ok(())
}

impl ApiGatewayV2 {
    fn check_rule(
        &self,
        ctx: &RequestContext,
        domain: &Value,
        id: &str,
        b: &Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let priority = b
            .get("priority")
            .and_then(Value::as_u64)
            .filter(|p| (1..=1_000_000).contains(p))
            .ok_or_else(|| bad_request("Priority must be between 1 and 1000000"))?;
        let taken = domain["routingRules"].as_object().is_some_and(|r| {
            r.iter()
                .any(|(other, r)| other != id && r["priority"] == priority)
        });
        if taken {
            return Err(conflict("A routing rule with this priority already exists"));
        }
        let when = b.get("conditions").cloned().unwrap_or(Value::Null);
        conditions(&when)?;
        let actions = b.get("actions").cloned().unwrap_or(Value::Null);
        let [action] = actions.as_array().map(Vec::as_slice).unwrap_or_default() else {
            return Err(bad_request("A routing rule has exactly one action"));
        };
        let invoke = &action["invokeApi"];
        let api = invoke["apiId"].as_str().unwrap_or_default();
        let stage = invoke["stage"].as_str().unwrap_or_default();
        let (account, region) = scope(ctx);
        let doc = self
            .host
            .state
            .get(NS, &ctx.sandbox, &format!("{account}/{region}/{api}"))
            .ok_or_else(|| not_found("API", api))?;
        if doc["stages"].get(stage).is_none() {
            return Err(not_found("Stage", stage));
        }
        let name = domain["domainName"].as_str().unwrap_or_default();
        Ok(json!({
            "routingRuleId": id,
            "routingRuleArn": format!(
                "arn:aws:apigateway:{region}:{account}:/domainnames/{name}/routingrules/{id}"
            ),
            "priority": priority,
            "conditions": when,
            "actions": actions,
        }))
    }

    pub(crate) fn rule_op(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut d = self.domain(ctx, input.param("DomainName").unwrap_or_default())?;
        let id = input.param("RoutingRuleId").unwrap_or_default().to_string();
        let found = d["routingRules"]
            .get(&id)
            .cloned()
            .ok_or_else(|| not_found("routing rule", &id));
        Ok(match ctx.op.as_str() {
            "CreateRoutingRule" => {
                let id = self.id(10);
                let rule = self.check_rule(ctx, &d, &id, &members(&input.body))?;
                d["routingRules"][&id] = rule.clone();
                self.save_domain(ctx, &d);
                OpOutput::json_status(201, rule)
            }
            "PutRoutingRule" => {
                found?;
                let rule = self.check_rule(ctx, &d, &id, &members(&input.body))?;
                d["routingRules"][&id] = rule.clone();
                self.save_domain(ctx, &d);
                OpOutput::json(rule)
            }
            "GetRoutingRule" => OpOutput::json(found?),
            "ListRoutingRules" => {
                let mut rules: Vec<Value> = d["routingRules"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(_, r)| r.clone())
                    .collect();
                rules.sort_by_key(|r| r["priority"].as_u64());
                let start: usize = match input.query("nextToken") {
                    None => 0,
                    Some(t) => t.parse().map_err(|_| bad_request("Invalid NextToken"))?,
                };
                let size = match input.query("maxResults") {
                    None => 100,
                    Some(n) => n
                        .parse::<usize>()
                        .ok()
                        .filter(|n| (1..=100).contains(n))
                        .ok_or_else(|| bad_request("MaxResults must be between 1 and 100"))?,
                };
                let page: Vec<Value> = rules.iter().skip(start).take(size).cloned().collect();
                let mut out = json!({"routingRules": page});
                if start + size < rules.len() {
                    out["nextToken"] = json!((start + size).to_string());
                }
                OpOutput::json(out)
            }
            _ => {
                found?;
                if let Some(o) = d["routingRules"].as_object_mut() {
                    o.remove(&id);
                }
                self.save_domain(ctx, &d);
                OpOutput::empty(204)
            }
        })
    }
}
