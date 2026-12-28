//! Retention policies, quotas, plan and settings of an account. They are recorded: no image is
//! deleted by a retention policy and no quota limits a push.

use crate::ContainerRegistry;
use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, Kind};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

static SETTING: Kind = Kind::new("icr.account", "Account setting");

impl ContainerRegistry {
    pub(crate) fn account_op(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        op: &str,
        reg: &str,
    ) -> Result<OpOutput, CloudError> {
        let (account, _, _) = records::scope(ctx);
        let prefix = format!("{reg}/{account}");
        let read = |what: &str, otherwise: Value| {
            self.records
                .find(ctx, &SETTING, &format!("{prefix}/{what}"))
                .unwrap_or(otherwise)
        };
        let write = |what: &str, v: &Value| {
            self.records
                .put(ctx, &SETTING, &format!("{prefix}/{what}"), v)
        };
        let owned = |namespace: &str| {
            self.mine(ctx, reg)
                .iter()
                .any(|n| n["name"] == namespace)
                .then_some(())
                .ok_or_else(|| not_found("Namespace", namespace))
        };
        let bad = |m: &str| records::invalid(m.to_string()).with_code("CRG0001E");
        let body = &input.body;
        let retention = |namespace: &str| {
            read(
                &format!("retention/{namespace}"),
                json!({"namespace": namespace, "images_per_repo": -1, "retain_untagged": false}),
            )
        };
        Ok(match op {
            "set_retention_policy" => {
                let namespace = body["namespace"].as_str().unwrap_or_default();
                owned(namespace)?;
                let mut v = retention(namespace);
                if let Some(n) = body["images_per_repo"].as_i64() {
                    if n < -1 {
                        return Err(bad("images_per_repo must be -1 or more"));
                    }
                    v["images_per_repo"] = json!(n);
                }
                if let Some(b) = body["retain_untagged"].as_bool() {
                    v["retain_untagged"] = json!(b);
                }
                write(&format!("retention/{namespace}"), &v)?;
                OpOutput::empty(204)
            }
            "get_retention_policy" => {
                let namespace = input.param("namespace").unwrap_or_default();
                owned(namespace)?;
                OpOutput::json(retention(namespace))
            }
            "list_retention_policies" => OpOutput::json(Value::Object(
                self.mine(ctx, reg)
                    .iter()
                    .filter_map(|n| n["name"].as_str())
                    .map(|n| (n.to_string(), retention(n)))
                    .collect(),
            )),
            "get_quota" => {
                let limit = read(
                    "quota",
                    json!({"storage_bytes": 536_870_912u64, "traffic_bytes": 5_368_709_120u64}),
                );
                OpOutput::json(json!({"limit": limit,
                    "usage": {"storage_bytes": 0, "traffic_bytes": 0}}))
            }
            "update_quota" => {
                let mut limit = read("quota", json!({}));
                for (field, stored) in [
                    ("storage_megabytes", "storage_bytes"),
                    ("traffic_megabytes", "traffic_bytes"),
                ] {
                    if let Some(n) = body[field].as_i64() {
                        if n < -1 {
                            return Err(bad("A quota must be -1 or more"));
                        }
                        limit[stored] = json!(if n < 0 { -1 } else { n * 1_048_576 });
                    }
                }
                write("quota", &limit)?;
                OpOutput::empty(204)
            }
            "get_settings" => {
                OpOutput::json(read("settings", json!({"platform_metrics": false})))
            }
            "update_settings" => {
                let on = body["platform_metrics"]
                    .as_bool()
                    .ok_or_else(|| bad("platform_metrics is required"))?;
                write("settings", &json!({"platform_metrics": on}))?;
                OpOutput::empty(204)
            }
            "get_plans" => OpOutput::json(read("plan", json!({"plan": "Free"}))),
            "update_plans" => {
                let plan = body["plan"]
                    .as_str()
                    .filter(|p| matches!(*p, "Free" | "Standard"))
                    .ok_or_else(|| bad("plan must be Free or Standard"))?;
                write("plan", &json!({"plan": plan}))?;
                OpOutput::empty(204)
            }
            _ => return Err(CloudError::not_implemented("containerregistry", op)),
        })
    }
}
