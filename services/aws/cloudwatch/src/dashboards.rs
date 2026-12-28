//! Dashboards: named JSON documents, global to the account.

use crate::{err, CloudWatch};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, RequestContext, Scope, Store};
use serde_json::{json, Value};

const NS: &str = "cloudwatch-dashboards";

fn account(ctx: &RequestContext) -> &str {
    match &ctx.scope {
        Scope::Aws { account, .. } => account,
        _ => "000000000000",
    }
}

fn missing(name: &str) -> CloudError {
    err(
        ErrorKind::NotFound,
        "ResourceNotFound",
        format!("Dashboard {name} does not exist"),
    )
    .with_status(404)
}

fn invalid(msg: &str) -> CloudError {
    err(ErrorKind::InvalidArgument, "InvalidParameterInput", msg)
}

impl CloudWatch {
    pub(crate) fn dashboard_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let store: Store<Value> = Store::new(self.host.state.clone(), NS);
        let prefix = format!("{}/", account(ctx));
        let name = b["DashboardName"].as_str().unwrap_or_default();
        let at = format!("{prefix}{name}");
        let arn = |n: &str| format!("arn:aws:cloudwatch::{}:dashboard/{n}", account(ctx));
        Ok(match op {
            "PutDashboard" => {
                let valid = !name.is_empty()
                    && name.len() <= 255
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
                if !valid {
                    return Err(invalid("The value for field DashboardName is not valid"));
                }
                let body = b["DashboardBody"].as_str().unwrap_or_default();
                let widgets = serde_json::from_str::<Value>(body)
                    .is_ok_and(|d| d["widgets"].is_array());
                if !widgets {
                    return Err(invalid(
                        "The dashboard body is invalid: it needs a widgets array",
                    ));
                }
                let record = json!({
                    "DashboardBody": body,
                    "LastModified": self.host.clock.now().unix_timestamp(),
                });
                store
                    .put(&ctx.sandbox, &at, &record)
                    .map_err(|e| CloudError::internal(e.to_string()))?;
                json!({"DashboardValidationMessages": []})
            }
            "GetDashboard" => {
                let d = store.get(&ctx.sandbox, &at).ok_or_else(|| missing(name))?;
                json!({"DashboardName": name, "DashboardArn": arn(name), "DashboardBody": d["DashboardBody"]})
            }
            "ListDashboards" => {
                let wanted = format!(
                    "{prefix}{}",
                    b["DashboardNamePrefix"].as_str().unwrap_or_default()
                );
                let mut all = store.list(&ctx.sandbox, &wanted);
                all.sort_by(|a, b| a.0.cmp(&b.0));
                let entries: Vec<Value> = all
                    .into_iter()
                    .map(|(k, d)| {
                        let n = k.strip_prefix(&prefix).unwrap_or(&k);
                        json!({
                            "DashboardName": n, "DashboardArn": arn(n),
                            "LastModified": d["LastModified"],
                            "Size": d["DashboardBody"].as_str().map_or(0, str::len),
                        })
                    })
                    .collect();
                json!({ "DashboardEntries": entries })
            }
            "DeleteDashboards" => {
                let names: Vec<&str> = b["DashboardNames"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                // All or nothing.
                for n in &names {
                    store
                        .get(&ctx.sandbox, &format!("{prefix}{n}"))
                        .ok_or_else(|| missing(n))?;
                }
                for n in &names {
                    store.delete(&ctx.sandbox, &format!("{prefix}{n}"));
                }
                json!({})
            }
            _ => return Err(CloudError::not_implemented("cloudwatch", op)),
        })
    }
}
