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
    (
        "App Configuration Data Owner",
        "5ae67dd6-50cb-40e7-96ff-dc2bfa4b606b",
        &[],
        &[],
        &[
            "Microsoft.AppConfiguration/configurationStores/*/read",
            "Microsoft.AppConfiguration/configurationStores/*/write",
            "Microsoft.AppConfiguration/configurationStores/*/delete",
        ],
    ),
    (
        "App Configuration Data Reader",
        "516239f1-63e1-4d78-a4de-a74fb236a071",
        &[],
        &[],
        &["Microsoft.AppConfiguration/configurationStores/*/read"],
    ),
    (
        "Storage Queue Data Contributor",
        "974c5e8b-45b9-4653-ba55-5f855dd0fb88",
        &["Microsoft.Storage/storageAccounts/queueServices/queues/*"],
        &[],
        &["Microsoft.Storage/storageAccounts/queueServices/queues/messages/*"],
    ),
    (
        "Storage Queue Data Message Processor",
        "8a0f0c08-91a1-4084-bc3d-661d67233fed",
        &[],
        &[],
        &[
            "Microsoft.Storage/storageAccounts/queueServices/queues/messages/read",
            "Microsoft.Storage/storageAccounts/queueServices/queues/messages/process/action",
        ],
    ),
    (
        "Storage Queue Data Message Sender",
        "c6a89b2d-59bc-44d0-9896-0f6e12d7b80a",
        &[],
        &[],
        &["Microsoft.Storage/storageAccounts/queueServices/queues/messages/add/action"],
    ),
    (
        "Storage Table Data Contributor",
        "0a9a7e1f-b9d0-4cc4-a60d-0319b160aaa3",
        &["Microsoft.Storage/storageAccounts/tableServices/tables/*"],
        &[],
        &["Microsoft.Storage/storageAccounts/tableServices/tables/entities/*"],
    ),
    (
        "Storage Table Data Reader",
        "76199698-9eea-4c19-bc75-cec21354c6b6",
        &["Microsoft.Storage/storageAccounts/tableServices/tables/read"],
        &[],
        &["Microsoft.Storage/storageAccounts/tableServices/tables/entities/read"],
    ),
    (
        "Cognitive Services OpenAI User",
        "5e0bd9bd-7b93-4f28-af87-19fc36ad61bd",
        &["Microsoft.CognitiveServices/*/read"],
        &[],
        &[
            "Microsoft.CognitiveServices/accounts/OpenAI/*/read",
            "Microsoft.CognitiveServices/accounts/OpenAI/deployments/chat/completions/action",
            "Microsoft.CognitiveServices/accounts/OpenAI/deployments/completions/action",
            "Microsoft.CognitiveServices/accounts/OpenAI/deployments/embeddings/action",
        ],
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
        Some(c) => abac::judge(c, env),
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
        if let Some(needed) = req.action.strip_prefix(crate::apps::ACTION_PREFIX) {
            return crate::apps::evaluate(&self.host, &sb, &req.principal, needed);
        }
        let service = req.context.get("mcle:service").map(String::as_str);
        if req.principal.kind == crate::NO_CREDENTIAL {
            return Decision::Allow {
                matched: vec!["no credential (RBAC does not apply)".into()],
            };
        }
        // Publishing credentials deploy to their own site; the service checks which.
        if req.principal.kind == crate::PUBLISHING && service == Some("functions") {
            return Decision::Allow {
                matched: vec!["publishing credentials (RBAC does not apply)".into()],
            };
        }
        if req.principal.kind == "anonymous" && matches!(service, Some("blob" | "queue" | "tables"))
        {
            return Decision::Allow {
                matched: vec!["shared key or SAS (RBAC does not apply)".into()],
            };
        }
        if req.principal.kind == crate::API_KEY {
            return Decision::Allow {
                matched: vec!["account key (RBAC does not apply)".into()],
            };
        }
        // Every resource a data-plane address can mean: MCLE does not keep account names
        // unique, and the data plane is addressed by name alone.
        let ids: Vec<String> = match (&req.resource, &req.scope) {
            (Some(r), _) if r.starts_with('/') => vec![arm_id(r)],
            (Some(r), Scope::Azure { subscription, .. }) if r.contains(".blob.") => {
                self.blob_ids(&sb, &subscription.to_string(), r)
            }
            (Some(r), _) => self.data_ids(&sb, r),
            _ => Vec::new(),
        };
        let ids = match (ids.is_empty(), &req.scope) {
            (false, _) => ids,
            (
                true,
                Scope::Azure {
                    subscription,
                    resource_group: Some(rg),
                    ..
                },
            ) => vec![format!("/subscriptions/{subscription}/resourceGroups/{rg}")],
            (true, Scope::Azure { subscription, .. }) => {
                vec![format!("/subscriptions/{subscription}")]
            }
            _ => vec!["/".into()],
        };
        // A grant must cover all of them; a deny on any one of them applies.
        let id = ancestor(&ids);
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
            let hit = ids.iter().chain([&id]).any(|id| {
                denies(
                    &d,
                    who,
                    &abac::Env {
                        action: &action,
                        id,
                        now: env.now,
                    },
                )
            });
            if hit {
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
    fn data_ids(&self, sb: &SandboxId, resource: &str) -> Vec<String> {
        let (host, path) = resource.split_once('/').unwrap_or((resource, ""));
        let Some((account, domain)) = host.split_once('.') else {
            return Vec::new();
        };
        let account = account.strip_suffix("-secondary").unwrap_or(account);
        let (provider, inner) = match domain.split('.').next().unwrap_or_default() {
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
            "communication" => ("microsoft.communication/communicationservices", ""),
            "openai" | "cognitiveservices" => ("microsoft.cognitiveservices/accounts", ""),
            _ if domain.contains(".eventgrid.") => ("microsoft.eventgrid/topics", ""),
            _ => return Vec::new(),
        };
        let suffix = format!("/{provider}/{}", account.to_ascii_lowercase());
        let mut path: Vec<&str> = path
            .split('/')
            .filter(|s| !s.is_empty() && *s != "*")
            .collect();
        // `table(PartitionKey='p',RowKey='r')` is an entity of `table`.
        if let (Some(first), true) = (path.first_mut(), inner.starts_with("tableServices")) {
            *first = first.split('(').next().unwrap_or(first);
        }
        let tail = match (path.is_empty(), inner) {
            (true, _) => String::new(),
            (false, "") => format!("/{}", path.join("/")),
            (false, inner) => format!("/{inner}/{}", path.join("/")),
        };
        distinct(
            CrudEngine::new(&self.host)
                .list_all_with_id_prefix(sb, "/")
                .into_iter()
                .filter(|r| {
                    let id = r.id.to_ascii_lowercase();
                    // A Cognitive Services host is named by the account's custom subdomain.
                    id.ends_with(&suffix)
                        // Domains are published to under the same host names as topics.
                        || (provider == "microsoft.eventgrid/topics"
                            && id.ends_with(&suffix.replace("/topics/", "/domains/")))
                        || (provider == "microsoft.cognitiveservices/accounts"
                            && r.body["properties"]["customSubDomainName"]
                                .as_str()
                                .is_some_and(|d| d.eq_ignore_ascii_case(account)))
                })
                .map(|r| arm_id(&r.id) + &tail),
        )
    }

    /// The ARM IDs behind a blob data-plane resource (`acct.blob.core.windows.net/c/b`).
    fn blob_ids(&self, sb: &SandboxId, subscription: &str, resource: &str) -> Vec<String> {
        let (host, path) = resource.split_once('/').unwrap_or((resource, ""));
        let account = host.split('.').next().unwrap_or_default();
        let account = account.strip_suffix("-secondary").unwrap_or(account);
        let suffix = format!("/storageaccounts/{}", account.to_ascii_lowercase());
        let mut bases = distinct(CrudEngine::new(&self.host)
            .list(sb, "account", "/")
            .into_iter()
            .filter(|r| r.id.to_ascii_lowercase().ends_with(&suffix))
            .filter_map(|r| {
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
            }));
        if bases.is_empty() {
            bases.push(format!(
                "/subscriptions/{subscription}/providers/Microsoft.Storage/storageAccounts/{account}"
            ));
        }
        let mut tail = "/blobServices/default".to_string();
        let (container, blob) = path.split_once('/').unwrap_or((path, ""));
        if !container.is_empty() && container != "*" {
            tail.push_str(&format!("/containers/{container}"));
            if !blob.is_empty() && blob != "*" {
                tail.push_str(&format!("/blobs/{blob}"));
            }
        }
        bases.into_iter().map(|base| base + &tail).collect()
    }
}

/// One of each ID, ignoring case.
fn distinct(ids: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    ids.filter(|id| seen.insert(id.to_ascii_lowercase()))
        .collect()
}

/// The deepest scope holding every ID: the ID itself where there is one.
fn ancestor(ids: &[String]) -> String {
    let [first, rest @ ..] = ids else {
        return "/".into();
    };
    if rest.is_empty() {
        return first.clone();
    }
    let parts: Vec<&str> = first.split('/').collect();
    let shared = rest.iter().fold(parts.len(), |n, id| {
        let same = parts.iter().zip(id.split('/'));
        n.min(same.take_while(|(a, b)| a.eq_ignore_ascii_case(b)).count())
    });
    match parts[..shared].join("/") {
        s if s.is_empty() => "/".into(),
        s => s,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn several_ids_are_judged_where_they_meet() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let meet = |v: &[&str]| ancestor(&ids(v));
        assert_eq!(
            meet(&["/subscriptions/s/resourceGroups/a/x"]),
            "/subscriptions/s/resourceGroups/a/x"
        );
        assert!(!contains(
            "/subscriptions/s/resourceGroups/a",
            &meet(&[
                "/subscriptions/s/resourceGroups/a/x",
                "/subscriptions/s/resourceGroups/b/x"
            ])
        ));
        assert!(contains(
            "/subscriptions/s",
            &meet(&[
                "/subscriptions/s/resourceGroups/a/x",
                "/subscriptions/s/resourceGroups/b/x"
            ])
        ));
        assert!(!contains(
            "/subscriptions/s",
            &meet(&["/subscriptions/s/x", "/subscriptions/t/x"])
        ));
    }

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
