//! Account resource policies and saved Logs Insights queries: stored documents, per region.

use crate::{error, parent, str_of, Logs};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, RequestContext, Store};
use serde_json::{json, Value};

const POLICIES: &str = "logs-resource-policies";
const QUERIES: &str = "logs-query-definitions";
const MAX_POLICIES: usize = 10;

fn missing(msg: &str) -> CloudError {
    error(ErrorKind::NotFound, "ResourceNotFoundException", msg)
}

fn invalid(msg: &str) -> CloudError {
    error(
        ErrorKind::InvalidArgument,
        "InvalidParameterException",
        msg,
    )
}

impl Logs {
    pub(crate) fn saved_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let policy_op = op.ends_with("ResourcePolicy") || op == "DescribeResourcePolicies";
        let store: Store<Value> = Store::new(
            self.host.state.clone(),
            if policy_op { POLICIES } else { QUERIES },
        );
        let prefix = format!("{}/", parent(ctx));
        let all = || {
            let mut all = store.list(&ctx.sandbox, &prefix);
            all.sort_by(|a, b| a.0.cmp(&b.0));
            all.into_iter().map(|(_, v)| v)
        };
        let now = self.host.clock.now();
        let millis = now.unix_timestamp() * 1000 + i64::from(now.millisecond());
        let save = |key: &str, v: &Value| {
            store
                .put(&ctx.sandbox, &format!("{prefix}{key}"), v)
                .map_err(|e| CloudError::internal(e.to_string()))
        };
        Ok(match op {
            "PutResourcePolicy" => {
                if !b["resourceArn"].is_null() {
                    return Err(invalid(
                        "MCLE does not support resource policies on a log group",
                    ));
                }
                let name = str_of(b, "policyName");
                let document = str_of(b, "policyDocument");
                if name.is_empty() {
                    return Err(invalid("policyName is required"));
                }
                if !serde_json::from_str::<Value>(document)
                    .is_ok_and(|d| d["Statement"].is_array() || d["Statement"].is_object())
                {
                    return Err(invalid("policyDocument is not a valid policy"));
                }
                if all().all(|p| p["policyName"] != name) && all().count() >= MAX_POLICIES {
                    return Err(error(
                        ErrorKind::InvalidArgument,
                        "LimitExceededException",
                        "Resource limit exceeded.",
                    ));
                }
                let record = json!({"policyName": name, "policyDocument": document, "lastUpdatedTime": millis});
                save(name, &record)?;
                json!({ "resourcePolicy": record })
            }
            "DescribeResourcePolicies" => {
                json!({"resourcePolicies": all().collect::<Vec<_>>()})
            }
            "DeleteResourcePolicy" => {
                let key = format!("{prefix}{}", str_of(b, "policyName"));
                store
                    .delete(&ctx.sandbox, &key)
                    .ok_or_else(|| missing("Policy not found"))?;
                json!({})
            }
            "PutQueryDefinition" => {
                let name = str_of(b, "name");
                let query = str_of(b, "queryString");
                if name.is_empty() || query.is_empty() {
                    return Err(invalid("name and queryString are required"));
                }
                let id = match str_of(b, "queryDefinitionId") {
                    "" => self.host.ids.uuid().to_string(),
                    id => {
                        store
                            .get(&ctx.sandbox, &format!("{prefix}{id}"))
                            .ok_or_else(|| missing("Query definition does not exist"))?;
                        id.to_string()
                    }
                };
                let mut record = json!({
                    "queryDefinitionId": id, "name": name, "queryString": query,
                    "lastModified": millis,
                    "logGroupNames": b.get("logGroupNames").cloned().unwrap_or_else(|| json!([])),
                });
                if let Some(l) = b.get("queryLanguage") {
                    record["queryLanguage"] = l.clone();
                }
                save(&id, &record)?;
                json!({ "queryDefinitionId": id })
            }
            "DescribeQueryDefinitions" => {
                let wanted = str_of(b, "queryDefinitionNamePrefix");
                let found: Vec<Value> = all()
                    .filter(|q| str_of(q, "name").starts_with(wanted))
                    .collect();
                json!({ "queryDefinitions": found })
            }
            "DeleteQueryDefinition" => {
                let key = format!("{prefix}{}", str_of(b, "queryDefinitionId"));
                store
                    .delete(&ctx.sandbox, &key)
                    .ok_or_else(|| missing("Query definition does not exist"))?;
                json!({"success": true})
            }
            _ => return Err(CloudError::not_implemented("logs", op)),
        })
    }
}
