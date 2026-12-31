//! IBM Cloud IAM access records (service IDs, API keys, trusted profiles, access groups and
//! their members, access policies) and policy evaluation (DESIGN.md §9.3).
//!
//! A policy applies when one of its subjects is the caller's `iam_id` or an access group the
//! caller belongs to, one of its roles grants the action, and every attribute of one of its
//! resources holds (see `target`). A policy with an attribute, operator, tag or time condition
//! that cannot be judged grants nothing, and the denial names it. Roles: Viewer/Reader grant read
//! verbs (`retrieve`, `list`, `read`, `get`, `get_…`, `list_…`), Operator/Editor/Writer add write verbs (not on
//! access policies or identities), Administrator/Manager grant everything. A sandbox with no
//! policies allows all. Context-based restriction rules (`cbr`) are checked first and apply
//! either way.

use mcle_sdk::{
    AuthzEvaluator, AuthzRequest, CloudId, Decision, Host, PolicySet, SandboxId, Store,
};
use serde_json::Value;
use std::collections::BTreeSet;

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
    let read = matches!(verb, "retrieve" | "list" | "read" | "get" | "view")
        || verb.starts_with("get_")
        || verb.starts_with("list_");
    match role {
        "Administrator" | "Manager" => true,
        "Editor" | "Operator" | "Writer" => {
            // Only the Manager role administers Event Streams topics.
            read || !(action.starts_with("iam-")
                || action.starts_with("iam.")
                || action == "messagehub.topic.manage")
        }
        "Viewer" | "Reader" => read,
        _ => false,
    }
}

/// Whether the custom role `role_crn` names lists `action`.
fn custom_grants(roles: &[Value], role_crn: &str, action: &str) -> bool {
    roles.iter().any(|r| {
        r["crn"] == role_crn
            && r["actions"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == action))
    })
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
        let target = crate::target::of(&self.host, &sb, req);
        if let Some(rule) = req
            .context
            .get("mcle:source-ip")
            .and_then(|ip| crate::cbr::denied(&self.host, &sb, &account, &target, ip))
        {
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
        let custom = all(&self.host, &sb, "role");
        let mut matched = Vec::new();
        let mut unjudged = BTreeSet::new();
        for p in policies.iter().filter(|p| p["state"] != "deleted") {
            let subject = p["subjects"].as_array().into_iter().flatten().any(|s| {
                let attrs = s["attributes"].as_array().map(Vec::as_slice);
                attrs.is_some_and(|all| {
                    !all.is_empty()
                        && all.iter().all(|a| {
                            a["value"]
                                .as_str()
                                .is_some_and(|v| match a["name"].as_str() {
                                    Some("iam_id") => v == me,
                                    Some("access_group_id") => groups.iter().any(|g| g == v),
                                    _ => false,
                                })
                        })
                })
            });
            let role = p["roles"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["role_id"].as_str())
                .any(|r| role_grants(r, &req.action) || custom_grants(&custom, r, &req.action));
            if !(subject && role) {
                continue;
            }
            let id = p["id"].as_str().unwrap_or_default();
            let mut cannot: BTreeSet<String> = ["rule", "pattern", "conditions"]
                .iter()
                .filter(|k| !p[**k].is_null())
                .map(|k| format!("policy {k}"))
                .collect();
            let resource = p["resources"].as_array().into_iter().flatten().any(|r| {
                if r["tags"].as_array().is_some_and(|t| !t.is_empty()) {
                    cannot.insert("tags".into());
                    return false;
                }
                let mut all = true;
                for a in r["attributes"].as_array().into_iter().flatten() {
                    match target.holds(&account, a) {
                        Some(holds) => all &= holds,
                        None => {
                            cannot.insert(format!(
                                "attribute {}",
                                a["name"].as_str().unwrap_or_default()
                            ));
                            all = false;
                        }
                    }
                }
                all
            });
            if resource && cannot.is_empty() {
                matched.push(id.to_string());
            } else {
                unjudged.extend(cannot.into_iter().map(|c| format!("policy {id}: {c}")));
            }
        }
        if matched.is_empty() {
            let mut reason = format!("no access policy grants {} to {me}", req.action);
            for u in unjudged {
                reason.push_str(&format!("; {u} cannot be judged for this request"));
            }
            Decision::Deny { reason, matched }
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
            viewer,
            "cloud-object-storage.bucket.get_bucket_config"
        ));
        assert!(!role_grants(
            viewer,
            "cloud-object-storage.bucket.put_bucket_config"
        ));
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
