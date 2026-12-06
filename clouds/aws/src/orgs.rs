//! AWS Organizations state, shared by the `organizations` service (which edits it) and the
//! evaluator (which applies its service control policies).
//!
//! One document per sandbox: the organization, its root, OUs, accounts (each with its parent),
//! policies, and policy attachments by target id.

use crate::authz::evaluate_documents;
use mcle_sdk::{Decision, Host, SandboxId, Store};
use serde_json::Value;
use std::collections::BTreeMap;

pub const NS: &str = "aws-organizations";
pub const SCP: &str = "SERVICE_CONTROL_POLICY";
pub const FULL_ACCESS: &str = "p-FullAWSAccess";

fn store(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), NS)
}

pub fn load(host: &Host, sb: &SandboxId) -> Option<Value> {
    store(host).get(sb, "org")
}

pub fn save(host: &Host, sb: &SandboxId, org: &Value) -> Result<(), mcle_sdk::CloudError> {
    store(host).put(sb, "org", org)
}

pub fn delete(host: &Host, sb: &SandboxId) {
    store(host).delete(sb, "org");
}

/// Whether service control policies are enabled on the organization's root.
pub fn scp_enabled(org: &Value) -> bool {
    org["root"]["PolicyTypes"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|t| t["Type"] == SCP && t["Status"] == "ENABLED")
}

/// The parent of `id` (an OU or account), or `None` at the root.
pub fn parent(org: &Value, id: &str) -> Option<String> {
    org["accounts"][id]["Parent"]
        .as_str()
        .or_else(|| org["ous"][id]["Parent"].as_str())
        .map(str::to_string)
}

/// Targets from the root down to `account`.
fn chain(org: &Value, account: &str) -> Vec<String> {
    let mut out = vec![account.to_string()];
    let mut at = account.to_string();
    while let Some(p) = parent(org, &at) {
        if out.contains(&p) {
            break;
        }
        out.push(p.clone());
        at = p;
    }
    out.reverse();
    out
}

/// The SCP decision for a principal in `account`: `None` when no SCP applies (no organization,
/// SCPs disabled, the management account, or an account outside the organization).
pub fn scp_decision(
    host: &Host,
    sb: &SandboxId,
    account: &str,
    action: &str,
    resource: Option<&str>,
    ctx: &BTreeMap<String, String>,
) -> Option<Decision> {
    let org = load(host, sb)?;
    if !scp_enabled(&org)
        || org["org"]["MasterAccountId"] == account
        || org["accounts"].get(account).is_none()
    {
        return None;
    }
    let mut matched = Vec::new();
    for target in chain(&org, account) {
        let docs: Vec<(String, Value)> = org["attachments"][&target]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|p| org["policies"][*p]["PolicySummary"]["Type"] == SCP)
            .filter_map(|p| {
                let content = org["policies"][p]["Content"].as_str()?;
                Some((
                    format!("scp/{target}/{p}"),
                    serde_json::from_str(content).ok()?,
                ))
            })
            .collect();
        match evaluate_documents(&docs, action, resource, ctx) {
            Decision::Deny { reason, matched } => {
                let reason = if reason == "explicit deny" {
                    "explicit deny in a service control policy".to_string()
                } else {
                    format!("no service control policy allows the {action} action")
                };
                return Some(Decision::Deny { reason, matched });
            }
            Decision::Allow { matched: m } => matched.extend(m),
        }
    }
    Some(Decision::Allow { matched })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chain_walks_to_root() {
        let org = json!({
            "ous": {"ou-1": {"Parent": "r-1"}, "ou-2": {"Parent": "ou-1"}},
            "accounts": {"111": {"Parent": "ou-2"}},
        });
        assert_eq!(chain(&org, "111"), vec!["r-1", "ou-1", "ou-2", "111"]);
    }
}
