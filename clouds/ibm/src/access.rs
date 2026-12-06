//! IBM Cloud IAM access records (service IDs, API keys, trusted profiles, access groups and
//! their members, access policies) and policy evaluation (DESIGN.md §9.3).
//!
//! A policy applies when one of its subjects is the caller's `iam_id` or an access group the
//! caller belongs to, and its resource attributes match: `accountId` (if set) and `serviceName`
//! (if set; compared with the action's service prefix, e.g. `resource-controller`). Roles:
//! Viewer/Reader grant read verbs (`retrieve`, `list`, `read`, `get`), Operator/Editor/Writer add
//! write verbs, Administrator/Manager grant everything. A sandbox with no policies allows all.
//! Context-based restriction rules (`cbr`) are checked first and apply either way.

use mcle_sdk::{
    AuthzEvaluator, AuthzRequest, CloudId, Decision, Host, PolicySet, SandboxId, Store,
};
use serde_json::Value;

pub const NS: &str = "ibm-iam-access";

pub fn store(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), NS)
}

/// Records of `kind` (`serviceid`, `apikey`, `profile`, `group`, `member`, `policy`).
pub fn all(host: &Host, sb: &SandboxId, kind: &str) -> Vec<Value> {
    store(host)
        .list(sb, &format!("{kind}/"))
        .into_iter()
        .map(|(_, v)| v)
        .collect()
}

/// The `iam_id` owning API key value `apikey`, if it was created through the API.
pub fn apikey_owner(host: &Host, apikey: &str) -> Option<String> {
    all(host, &SandboxId::default(), "apikey")
        .into_iter()
        .find(|k| k["apikey"] == apikey)
        .and_then(|k| k["iam_id"].as_str().map(str::to_string))
}

fn role_grants(role_crn: &str, action: &str) -> bool {
    let role = role_crn.rsplit(':').next().unwrap_or_default();
    let verb = action.rsplit('.').next().unwrap_or_default();
    let read = matches!(verb, "retrieve" | "list" | "read" | "get" | "view");
    match role {
        "Administrator" | "Manager" => true,
        "Editor" | "Operator" | "Writer" => !action.starts_with("iam-"),
        "Viewer" | "Reader" => read,
        _ => false,
    }
}

fn attr<'a>(attrs: &'a Value, name: &str) -> Option<&'a str> {
    attrs
        .as_array()?
        .iter()
        .find(|a| a["name"] == name)
        .and_then(|a| a["value"].as_str())
}

pub struct IbmEvaluator {
    host: Host,
}

impl IbmEvaluator {
    pub fn new(host: &Host) -> Self {
        IbmEvaluator { host: host.clone() }
    }
}

impl AuthzEvaluator for IbmEvaluator {
    fn cloud(&self) -> CloudId {
        CloudId::IBM
    }

    fn evaluate(&self, req: &AuthzRequest, _policies: &PolicySet) -> Decision {
        let sb = SandboxId(
            req.context
                .get("mcle:sandbox")
                .cloned()
                .unwrap_or_else(|| "default".into()),
        );
        let account = req.principal.account.clone().unwrap_or_default();
        if let Some(rule) = req.context.get("mcle:source-ip").and_then(|ip| {
            crate::cbr::denied(
                &self.host,
                &sb,
                &account,
                &req.action,
                req.resource.as_deref(),
                ip,
            )
        }) {
            return Decision::Deny {
                reason: format!(
                    "context-based restriction rule {rule} denies requests from {}",
                    req.context["mcle:source-ip"]
                ),
                matched: vec![rule],
            };
        }
        let policies = all(&self.host, &sb, "policy");
        if policies.is_empty() {
            return Decision::Allow {
                matched: vec!["no access policies (IAM not modelled)".into()],
            };
        }
        let me = req.principal.id.as_str();
        let groups: Vec<String> = all(&self.host, &sb, "member")
            .into_iter()
            .filter(|m| m["iam_id"] == me)
            .filter_map(|m| m["group_id"].as_str().map(str::to_string))
            .collect();
        let service = req.action.split('.').next().unwrap_or_default();
        let mut matched = Vec::new();
        for p in &policies {
            let subject = p["subjects"].as_array().into_iter().flatten().any(|s| {
                attr(&s["attributes"], "iam_id") == Some(me)
                    || attr(&s["attributes"], "access_group_id")
                        .is_some_and(|g| groups.iter().any(|x| x == g))
            });
            let resource = p["resources"].as_array().into_iter().flatten().any(|r| {
                let a = &r["attributes"];
                attr(a, "accountId").is_none_or(|x| account.is_empty() || x == account)
                    && attr(a, "serviceName").is_none_or(|x| x == service)
            });
            let role = p["roles"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["role_id"].as_str())
                .any(|r| role_grants(r, &req.action));
            if subject && resource && role {
                matched.push(p["id"].as_str().unwrap_or_default().to_string());
            }
        }
        if matched.is_empty() {
            Decision::Deny {
                reason: format!("no access policy grants {} to {me}", req.action),
                matched,
            }
        } else {
            Decision::Allow { matched }
        }
    }
}

/// RFC 3339 timestamp for record fields.
pub fn now(host: &Host) -> String {
    crate::ts(host.clock.now())
}

/// Saves `v` as `{kind}/{id}`.
pub fn put(
    host: &Host,
    sb: &SandboxId,
    kind: &str,
    id: &str,
    v: &Value,
) -> Result<(), mcle_sdk::CloudError> {
    store(host).put(sb, &format!("{kind}/{id}"), v)
}

pub fn get(host: &Host, sb: &SandboxId, kind: &str, id: &str) -> Option<Value> {
    store(host).get(sb, &format!("{kind}/{id}"))
}

pub fn delete(host: &Host, sb: &SandboxId, kind: &str, id: &str) -> Option<Value> {
    store(host).delete(sb, &format!("{kind}/{id}"))
}

pub fn not_found(what: &str, id: &str) -> mcle_sdk::CloudError {
    mcle_sdk::CloudError::new(
        mcle_sdk::error::ErrorKind::NotFound,
        format!("{what} {id} not found."),
    )
    .with_code("not_found")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn roles() {
        let viewer = "crn:v1:bluemix:public:iam::::role:Viewer";
        assert!(role_grants(viewer, "resource-controller.instance.retrieve"));
        assert!(!role_grants(viewer, "resource-controller.instance.create"));
        assert!(role_grants(
            "crn:v1:bluemix:public:iam::::role:Editor",
            "resource-controller.instance.create"
        ));
        assert!(!role_grants(
            "crn:v1:bluemix:public:iam::::role:Editor",
            "iam-identity.serviceid.create"
        ));
        assert!(role_grants(
            "crn:v1:bluemix:public:iam::::serviceRole:Manager",
            "secrets-manager.secret.create"
        ));
    }
}
