//! Data protection policies: kept and returned. Only auditing statements are accepted, as
//! MCLE inspects no message content.

use crate::publish::invalid;
use crate::Sns;
use mcle_sdk::{CloudError, RequestContext, Store};
use serde_json::Value;

const MAX: usize = 30720;

fn check(policy: &str) -> Result<(), CloudError> {
    if policy.len() > MAX {
        return Err(invalid(
            "Invalid parameter: DataProtectionPolicy is too long",
        ));
    }
    let v: Value = serde_json::from_str(policy)
        .map_err(|_| invalid("Invalid parameter: DataProtectionPolicy is not valid JSON"))?;
    let statements = v["Statement"]
        .as_array()
        .filter(|s| !s.is_empty() && v["Name"].is_string() && v["Version"].is_string())
        .ok_or_else(|| {
            invalid("Invalid parameter: DataProtectionPolicy needs Name, Version and Statement")
        })?;
    for s in statements {
        let operation = s["Operation"].as_object();
        let audit_only = operation.is_some_and(|o| o.len() == 1 && o.contains_key("Audit"));
        let destination = s["Operation"]["Audit"]["FindingsDestination"]
            .as_object()
            .is_some_and(|d| !d.is_empty());
        if !audit_only || destination {
            return Err(invalid(
                "Invalid parameter: MCLE inspects no message content, so only Audit operations without a FindingsDestination are accepted",
            ));
        }
    }
    Ok(())
}

impl Sns {
    fn policies(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "sns-data-protection")
    }

    pub(crate) fn put_protection(
        &self,
        ctx: &RequestContext,
        topic: &str,
        policy: &str,
    ) -> Result<(), CloudError> {
        self.topic(ctx, topic)?;
        if policy.is_empty() {
            self.policies().delete(&ctx.sandbox, topic);
            return Ok(());
        }
        check(policy)?;
        self.policies()
            .put(&ctx.sandbox, topic, &Value::String(policy.to_string()))?;
        Ok(())
    }

    pub(crate) fn protection(
        &self,
        ctx: &RequestContext,
        topic: &str,
    ) -> Result<String, CloudError> {
        self.topic(ctx, topic)?;
        Ok(self
            .policies()
            .get(&ctx.sandbox, topic)
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default())
    }

    /// Checked before a topic is created with a policy.
    pub(crate) fn check_protection(policy: Option<&str>) -> Result<(), CloudError> {
        policy.filter(|p| !p.is_empty()).map_or(Ok(()), check)
    }

    pub(crate) fn forget_protection(&self, ctx: &RequestContext, topic: &str) {
        self.policies().delete(&ctx.sandbox, topic);
    }
}
