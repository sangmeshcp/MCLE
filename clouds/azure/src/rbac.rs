//! Azure RBAC: role assignments, role definitions (built-in and custom) and their evaluation
//! (DESIGN.md §9.3). Shared by the `authorization` service and the evaluator.
//!
//! Evaluation: when a sandbox has no role assignments at all, RBAC is treated as unmodelled and
//! every call is allowed. Otherwise the caller (token `oid`) needs an assignment whose scope
//! contains the request's resource ID and whose role grants the action through
//! `actions`/`dataActions` without a matching `notActions`/`notDataActions`.

use mcle_sdk::{
    AuthzEvaluator, AuthzRequest, CloudId, Decision, Host, PolicySet, SandboxId, Scope, Store,
};
use serde_json::{json, Value};

pub const ASSIGNMENTS: &str = "azure-rbac-assignments";
pub const DEFINITIONS: &str = "azure-rbac-definitions";

/// (name, id, actions, notActions, dataActions).
type BuiltIn = (
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
    &'static [&'static str],
);

const BUILT_IN: &[BuiltIn] = &[
    (
        "Owner",
        "8e3af657-a8ff-443c-a75c-2fe8c4bcb635",
        &["*"],
        &[],
        &[],
    ),
    (
        "Contributor",
        "b24988ac-6180-42a0-ab88-20f7382dd24c",
        &["*"],
        &[
            "Microsoft.Authorization/*/Delete",
            "Microsoft.Authorization/*/Write",
            "Microsoft.Authorization/elevateAccess/Action",
            "Microsoft.Blueprint/blueprintAssignments/write",
            "Microsoft.Blueprint/blueprintAssignments/delete",
        ],
        &[],
    ),
    (
        "Reader",
        "acdd72a7-3385-48ef-bd42-f606fba81ae7",
        &["*/read"],
        &[],
        &[],
    ),
    (
        "User Access Administrator",
        "18d7d88d-d35e-4fb5-a5c3-7773c20a72d9",
        &["*/read", "Microsoft.Authorization/*", "Microsoft.Support/*"],
        &[],
        &[],
    ),
    (
        "Key Vault Administrator",
        "00482a5a-887f-4fb3-b363-3b7fe8e74483",
        &[
            "Microsoft.Authorization/*/read",
            "Microsoft.Resources/subscriptions/resourceGroups/read",
            "Microsoft.KeyVault/vaults/*/read",
        ],
        &[],
        &["Microsoft.KeyVault/vaults/*"],
    ),
    (
        "Key Vault Secrets User",
        "4633458b-17de-408a-b874-0445c86b69e6",
        &[],
        &[],
        &[
            "Microsoft.KeyVault/vaults/secrets/getSecret/action",
            "Microsoft.KeyVault/vaults/secrets/readMetadata/action",
        ],
    ),
    (
        "Storage Blob Data Contributor",
        "ba92f5b4-2d11-453d-a403-e96b0029c9fe",
        &[
            "Microsoft.Storage/storageAccounts/blobServices/containers/*",
            "Microsoft.Storage/storageAccounts/blobServices/generateUserDelegationKey/action",
        ],
        &[],
        &["Microsoft.Storage/storageAccounts/blobServices/containers/blobs/*"],
    ),
    (
        "Storage Blob Data Reader",
        "2a2b9908-6ea1-4ae2-8e65-a410df84e7d1",
        &[
            "Microsoft.Storage/storageAccounts/blobServices/containers/read",
            "Microsoft.Storage/storageAccounts/blobServices/generateUserDelegationKey/action",
        ],
        &[],
        &["Microsoft.Storage/storageAccounts/blobServices/containers/blobs/read"],
    ),
];

pub fn assignments(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), ASSIGNMENTS)
}

pub fn definitions(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), DEFINITIONS)
}

/// A role definition document as ARM returns it, with `id` under `scope`.
pub fn definition_doc(scope: &str, guid: &str, body: &Value) -> Value {
    let mut d = body.clone();
    d["id"] = json!(format!(
        "{}/providers/Microsoft.Authorization/roleDefinitions/{guid}",
        scope.trim_end_matches('/')
    ));
    d["name"] = json!(guid);
    d["type"] = json!("Microsoft.Authorization/roleDefinitions");
    d
}

pub fn built_in() -> Vec<(String, Value)> {
    BUILT_IN
        .iter()
        .map(|(name, id, actions, not_actions, data_actions)| {
            (
                id.to_string(),
                json!({"properties": {
                    "roleName": name,
                    "type": "BuiltInRole",
                    "description": format!("{name} (MCLE built-in)"),
                    "assignableScopes": ["/"],
                    "permissions": [{"actions": actions, "notActions": not_actions, "dataActions": data_actions, "notDataActions": []}],
                }}),
            )
        })
        .collect()
}

/// The definition with GUID `guid`: built-in, or custom in sandbox `sb`.
pub fn definition(host: &Host, sb: &SandboxId, guid: &str) -> Option<Value> {
    let guid = guid.to_ascii_lowercase();
    built_in()
        .into_iter()
        .find(|(id, _)| *id == guid)
        .map(|(_, d)| d)
        .or_else(|| definitions(host).get(sb, &guid))
}

fn glob(pattern: &str, value: &str) -> bool {
    let (p, v) = (pattern.to_ascii_lowercase(), value.to_ascii_lowercase());
    let parts: Vec<&str> = p.split('*').collect();
    if parts.len() == 1 {
        return p == v;
    }
    let mut rest = v.as_str();
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(part) else {
                return false;
            };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            let Some(at) = rest.find(part) else {
                return false;
            };
            rest = &rest[at + part.len()..];
        }
    }
    true
}

fn list<'a>(perm: &'a Value, key: &str) -> Vec<&'a str> {
    perm.get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// Whether a role definition grants `action`.
pub fn grants(def: &Value, action: &str) -> bool {
    def.pointer("/properties/permissions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|p| {
            let control = list(p, "actions").iter().any(|a| glob(a, action))
                && !list(p, "notActions").iter().any(|a| glob(a, action));
            let data = list(p, "dataActions").iter().any(|a| glob(a, action))
                && !list(p, "notDataActions").iter().any(|a| glob(a, action));
            control || data
        })
}

/// `Microsoft.KeyVault/vaults` from `/subscriptions/…/providers/Microsoft.KeyVault/vaults/kv`.
pub fn resource_type(id: &str) -> Option<String> {
    let (_, rest) = id.rsplit_once("/providers/")?;
    let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    let mut parts = vec![*segs.first()?];
    parts.extend(segs.iter().skip(1).step_by(2));
    Some(parts.join("/"))
}

/// Whether assignment scope `scope` contains resource `id`.
pub fn contains(scope: &str, id: &str) -> bool {
    let (s, i) = (
        scope.trim_end_matches('/').to_ascii_lowercase(),
        id.to_ascii_lowercase(),
    );
    s.is_empty() || i == s || i.starts_with(&format!("{s}/"))
}

pub struct AzureEvaluator {
    host: Host,
}

impl AzureEvaluator {
    pub fn new(host: &Host) -> Self {
        AzureEvaluator { host: host.clone() }
    }
}

impl AuthzEvaluator for AzureEvaluator {
    fn cloud(&self) -> CloudId {
        CloudId::AZURE
    }

    fn evaluate(&self, req: &AuthzRequest, _policies: &PolicySet) -> Decision {
        let sb = SandboxId(
            req.context
                .get("mcle:sandbox")
                .cloned()
                .unwrap_or_else(|| "default".into()),
        );
        let all = assignments(&self.host).list(&sb, "");
        if all.is_empty() {
            return Decision::Allow {
                matched: vec!["no role assignments (RBAC not modelled)".into()],
            };
        }
        let id = match (&req.resource, &req.scope) {
            (Some(r), _) if r.starts_with("/subscriptions/") => r.clone(),
            (
                _,
                Scope::Azure {
                    subscription,
                    resource_group: Some(rg),
                    ..
                },
            ) => format!("/subscriptions/{subscription}/resourceGroups/{rg}"),
            (_, Scope::Azure { subscription, .. }) => format!("/subscriptions/{subscription}"),
            _ => "/".into(),
        };
        let action = match req.action.strip_prefix("{resourceType}") {
            Some(verb) => format!(
                "{}{verb}",
                resource_type(&id).unwrap_or_else(|| "Microsoft.Resources/resources".into())
            ),
            None => req.action.clone(),
        };
        let mut matched = Vec::new();
        for (_, a) in &all {
            let p = &a["properties"];
            if !p["principalId"]
                .as_str()
                .is_some_and(|x| x.eq_ignore_ascii_case(&req.principal.id))
            {
                continue;
            }
            if !contains(p["scope"].as_str().unwrap_or("/"), &id) {
                continue;
            }
            let guid = p["roleDefinitionId"]
                .as_str()
                .and_then(|r| r.rsplit('/').next())
                .unwrap_or_default();
            if let Some(def) = definition(&self.host, &sb, guid) {
                if grants(&def, &action) {
                    matched.push(format!(
                        "{} ({})",
                        a["id"].as_str().unwrap_or_default(),
                        def.pointer("/properties/roleName")
                            .and_then(Value::as_str)
                            .unwrap_or(guid)
                    ));
                }
            }
        }
        if matched.is_empty() {
            Decision::Deny {
                reason: format!("no role assignment grants {action} at {id}"),
                matched,
            }
        } else {
            Decision::Allow { matched }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn roles_scopes_and_types() {
        let defs = built_in();
        let get = |n: &str| {
            defs.iter()
                .find(|(_, d)| d.pointer("/properties/roleName") == Some(&json!(n)))
                .unwrap()
                .1
                .clone()
        };
        assert!(grants(&get("Reader"), "Microsoft.KeyVault/vaults/read"));
        assert!(!grants(&get("Reader"), "Microsoft.KeyVault/vaults/write"));
        assert!(grants(
            &get("Contributor"),
            "Microsoft.KeyVault/vaults/write"
        ));
        assert!(!grants(
            &get("Contributor"),
            "Microsoft.Authorization/roleAssignments/write"
        ));
        assert!(grants(
            &get("Key Vault Secrets User"),
            "Microsoft.KeyVault/vaults/secrets/getSecret/action"
        ));
        assert_eq!(resource_type("/subscriptions/s/resourceGroups/rg/providers/Microsoft.Storage/storageAccounts/a/blobServices/default").unwrap(), "Microsoft.Storage/storageAccounts/blobServices");
        assert!(contains(
            "/subscriptions/S/resourceGroups/rg",
            "/subscriptions/s/resourcegroups/RG/providers/x/y/z"
        ));
        assert!(!contains(
            "/subscriptions/s/resourceGroups/rg",
            "/subscriptions/s/resourceGroups/rg2"
        ));
    }
}
