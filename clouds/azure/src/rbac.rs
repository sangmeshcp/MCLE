//! Azure RBAC: role assignments, role definitions (built-in and custom) and their evaluation
//! (DESIGN.md §9.3). Shared by the `authorization` service and the evaluator.
//!
//! Evaluation: when a sandbox has no role assignments at all, RBAC is treated as unmodelled and
//! every call is allowed. Otherwise the caller (token `oid`) needs an assignment whose scope
//! contains the request's resource ID and whose role grants the action through
//! `actions`/`dataActions` without a matching `notActions`/`notDataActions`, and whose ABAC
//! `condition`, if any, holds. Deny assignments are checked first and apply even when there are
//! no role assignments.

use crate::abac;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{
    AuthzEvaluator, AuthzRequest, CloudId, Decision, Host, PolicySet, SandboxId, Scope, Store,
};
use serde_json::{json, Value};

pub const ASSIGNMENTS: &str = "azure-rbac-assignments";
pub const DEFINITIONS: &str = "azure-rbac-definitions";
pub const DENY: &str = "azure-rbac-deny-assignments";
/// The principal ID that stands for everyone in a deny assignment.
pub const EVERYONE: &str = "00000000-0000-0000-0000-000000000000";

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

pub fn deny_assignments(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), DENY)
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

fn permits(perms: Option<&Value>, action: &str) -> bool {
    perms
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

/// Whether a role definition grants `action`.
pub fn grants(def: &Value, action: &str) -> bool {
    permits(def.pointer("/properties/permissions"), action)
}

/// `None` when the condition cannot be judged, which grants nothing and lifts no deny.
fn condition_holds(props: &Value, env: &abac::Env) -> Option<bool> {
    match props["condition"].as_str().filter(|c| !c.trim().is_empty()) {
        Some(c) => abac::evaluate(c, env),
        None => Some(true),
    }
}

fn names(props: &Value, key: &str, who: &str) -> bool {
    props[key].as_array().into_iter().flatten().any(|p| {
        p["id"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(who) || id == EVERYONE)
    })
}

/// Whether deny assignment `d` blocks `who` from `env.action` on `env.id`.
pub fn denies(d: &Value, who: &str, env: &abac::Env) -> bool {
    let p = &d["properties"];
    let scope = p["scope"].as_str().unwrap_or("/");
    let in_scope = if p["doNotApplyToChildScopes"].as_bool() == Some(true) {
        scope.trim_end_matches('/').eq_ignore_ascii_case(env.id)
    } else {
        contains(scope, env.id)
    };
    in_scope
        && names(p, "principals", who)
        && !p["excludePrincipals"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|x| {
                x["id"]
                    .as_str()
                    .is_some_and(|id| id.eq_ignore_ascii_case(who))
            })
        && permits(p.get("permissions"), env.action)
        && condition_holds(p, env) != Some(false)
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
        let service = req.context.get("mcle:service").map(String::as_str);
        if req.principal.kind == "anonymous" && matches!(service, Some("blob" | "queue")) {
            return Decision::Allow {
                matched: vec!["shared key or SAS (RBAC does not apply)".into()],
            };
        }
        let id = match (&req.resource, &req.scope) {
            (Some(r), _) if r.starts_with('/') => arm_id(r),
            (Some(r), Scope::Azure { subscription, .. }) if r.contains(".blob.") => {
                self.blob_id(&sb, &subscription.to_string(), r)
            }
            (Some(r), _) if self.data_id(&sb, r).is_some() => {
                self.data_id(&sb, r).unwrap_or_default()
            }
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
        let env = abac::Env {
            action: &action,
            id: &id,
            now: self.host.clock.now(),
        };
        let who = &req.principal.id;
        for (_, d) in deny_assignments(&self.host).list(&sb, "") {
            if denies(&d, who, &env) {
                let p = &d["properties"];
                return Decision::Deny {
                    reason: format!(
                        "deny assignment with name '{}' and Id '{}' at scope '{}'",
                        p["denyAssignmentName"].as_str().unwrap_or_default(),
                        d["name"].as_str().unwrap_or_default(),
                        p["scope"].as_str().unwrap_or_default(),
                    ),
                    matched: vec![d["id"].as_str().unwrap_or_default().to_string()],
                };
            }
        }
        let all = assignments(&self.host).list(&sb, "");
        if all.is_empty() {
            return Decision::Allow {
                matched: vec!["no role assignments (RBAC not modelled)".into()],
            };
        }
        let mut matched = Vec::new();
        for (_, a) in &all {
            let p = &a["properties"];
            if !p["principalId"]
                .as_str()
                .is_some_and(|x| x.eq_ignore_ascii_case(who))
            {
                continue;
            }
            if !contains(p["scope"].as_str().unwrap_or("/"), &id)
                || condition_holds(p, &env) != Some(true)
            {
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

/// `/{scope}/…` substitutes a scope that starts with a slash of its own, or none.
fn arm_id(resource: &str) -> String {
    let segments: Vec<&str> = resource.split('/').filter(|s| !s.is_empty()).collect();
    format!("/{}", segments.join("/"))
}

impl AzureEvaluator {
    /// The ARM ID behind a data-plane resource (`name.vault.azure.net/secrets/s`). `None` when
    /// the host names no account MCLE has, which leaves only the subscription to judge on.
    fn data_id(&self, sb: &SandboxId, resource: &str) -> Option<String> {
        let (host, path) = resource.split_once('/').unwrap_or((resource, ""));
        let (account, domain) = host.split_once('.')?;
        let account = account.strip_suffix("-secondary").unwrap_or(account);
        let (provider, inner) = match domain.split('.').next()? {
            "vault" => ("microsoft.keyvault/vaults", ""),
            "queue" => (
                "microsoft.storage/storageaccounts",
                "queueServices/default/queues",
            ),
            "table" => (
                "microsoft.storage/storageaccounts",
                "tableServices/default/tables",
            ),
            "documents" => ("microsoft.documentdb/databaseaccounts", ""),
            "azconfig" => ("microsoft.appconfiguration/configurationstores", ""),
            _ if domain.contains(".eventgrid.") => ("microsoft.eventgrid/topics", ""),
            _ => return None,
        };
        let suffix = format!("/{provider}/{}", account.to_ascii_lowercase());
        let base = CrudEngine::new(&self.host)
            .list_all_with_id_prefix(sb, "/")
            .into_iter()
            .map(|r| arm_id(&r.id))
            .find(|id| id.to_ascii_lowercase().ends_with(&suffix))?;
        let path: Vec<&str> = path
            .split('/')
            .filter(|s| !s.is_empty() && *s != "*")
            .collect();
        if path.is_empty() {
            return Some(base);
        }
        Some(match inner {
            "" => format!("{base}/{}", path.join("/")),
            inner => format!("{base}/{inner}/{}", path.join("/")),
        })
    }

    /// The ARM ID behind a blob data-plane resource (`acct.blob.core.windows.net/c/b`).
    fn blob_id(&self, sb: &SandboxId, subscription: &str, resource: &str) -> String {
        let (host, path) = resource.split_once('/').unwrap_or((resource, ""));
        let account = host.split('.').next().unwrap_or_default();
        let account = account.strip_suffix("-secondary").unwrap_or(account);
        let suffix = format!("/storageaccounts/{}", account.to_ascii_lowercase());
        let base = CrudEngine::new(&self.host)
            .list(sb, "account", "/")
            .into_iter()
            .find(|r| r.id.to_ascii_lowercase().ends_with(&suffix))
            .and_then(|r| {
                let (prefix, _) = r.id.rsplit_once("/providers/")?;
                let segs: Vec<&str> = prefix.split('/').collect();
                let rg = segs
                    .iter()
                    .position(|x| x.eq_ignore_ascii_case("resourceGroups"))
                    .and_then(|i| segs.get(i + 1))?;
                Some(format!(
                    "/subscriptions/{}/resourceGroups/{rg}/providers/Microsoft.Storage/storageAccounts/{}",
                    segs.get(2)?,
                    r.name
                ))
            })
            .unwrap_or_else(|| {
                format!("/subscriptions/{subscription}/providers/Microsoft.Storage/storageAccounts/{account}")
            });
        let mut out = format!("{base}/blobServices/default");
        let (container, blob) = path.split_once('/').unwrap_or((path, ""));
        if !container.is_empty() && container != "*" {
            out.push_str(&format!("/containers/{container}"));
            if !blob.is_empty() && blob != "*" {
                out.push_str(&format!("/blobs/{blob}"));
            }
        }
        out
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
