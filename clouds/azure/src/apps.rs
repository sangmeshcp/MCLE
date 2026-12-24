//! App registrations: what Microsoft Graph writes, the token endpoint checks and the evaluator
//! reads. Applications, users and groups are directory engine records; service principals and
//! app role assignments are here.

use crate::tokens;
use mcle_engine_directory::{Client, Directory};
use mcle_sdk::{Decision, Host, Principal, SandboxId, Store};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const GRAPH_APP_ID: &str = "00000003-0000-0000-c000-000000000000";
pub const GRAPH_AUDIENCES: &[&str] = &[
    "https://graph.microsoft.com",
    "https://graph.microsoft.com/",
    GRAPH_APP_ID,
];
/// The prefix of an `iam_action` that is a Microsoft Graph application permission.
pub const ACTION_PREFIX: &str = "graph:";

/// The Graph application permissions MCLE judges, with their app role ids. Any other is refused
/// when it is assigned.
pub const GRAPH_ROLES: &[(&str, &str)] = &[
    (
        "Application.Read.All",
        "9a5d68dd-52b0-4cc2-bd40-abcf44ac3a30",
    ),
    (
        "Application.ReadWrite.All",
        "1bfefb4e-e0b5-418b-a88f-73c46d2cc8e9",
    ),
    (
        "AppRoleAssignment.ReadWrite.All",
        "06b708a9-e830-4db3-a914-8e69da51d44f",
    ),
    ("Directory.Read.All", "7ab1d382-f21e-4acd-a863-ba3e13f7da61"),
    ("Group.Read.All", "5b567255-7703-4780-807c-7be8301ae99b"),
    (
        "Group.ReadWrite.All",
        "62a82d76-70ea-41e2-9197-370581804d09",
    ),
    ("User.Read.All", "df021288-bdef-4463-88db-98f22de89214"),
    ("User.ReadWrite.All", "741f803b-c850-494e-b5df-cde7c675a1ca"),
];

const PRINCIPALS: &str = "entra-serviceprincipals";
const ASSIGNMENTS: &str = "entra-approleassignments";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServicePrincipal {
    pub id: String,
    pub app_id: String,
    pub tenant: String,
    pub display_name: String,
    pub account_enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Assignment {
    pub id: String,
    pub app_role_id: String,
    pub principal_id: String,
    pub resource_id: String,
    pub principal_type: String,
}

pub fn pool(tenant: &str) -> String {
    format!("entra:{tenant}")
}

pub fn graph_principal_id() -> String {
    tokens::object_id(GRAPH_APP_ID)
}

pub fn principals(host: &Host) -> Store<ServicePrincipal> {
    Store::new(host.state.clone(), PRINCIPALS)
}

/// Keyed `<resource service principal>/<assignment>`.
pub fn assignments(host: &Host) -> Store<Assignment> {
    Store::new(host.state.clone(), ASSIGNMENTS)
}

/// The registration of `client_id` in this sandbox, if it has one.
pub fn application(host: &Host, sb: &SandboxId, client_id: &str) -> Option<Client> {
    Directory::new(host)
        .client(sb, &client_id.to_ascii_lowercase())
        .ok()
        .filter(|c| c.pool.starts_with("entra:"))
}

/// Whether `client_id` is registered in a sandbox other than `sb`. Such an id is not an
/// unregistered one anywhere: its credentials are its registration's alone.
pub fn registered_elsewhere(host: &Host, sb: &SandboxId, client_id: &str) -> bool {
    mcle_engine_directory::sandbox_of(host, &client_id.to_ascii_lowercase())
        .is_some_and(|owner| owner != *sb && application(host, &owner, client_id).is_some())
}

/// Every registration of a tenant.
pub fn applications(host: &Host, sb: &SandboxId, tenant: &str) -> Vec<Client> {
    Directory::new(host).clients(sb, &pool(tenant))
}

/// The registration a scope's resource names: by app id or identifier URI.
pub fn resource_application(
    host: &Host,
    sb: &SandboxId,
    tenant: &str,
    resource: &str,
) -> Option<Client> {
    applications(host, sb, tenant).into_iter().find(|a| {
        a.id == resource
            || a.settings["identifierUris"]
                .as_array()
                .is_some_and(|u| u.iter().any(|u| u == resource))
    })
}

/// The values of the app roles `client_id` holds on `resource`, for a token's `roles` claim.
pub fn roles(
    host: &Host,
    sb: &SandboxId,
    tenant: &str,
    client_id: &str,
    resource: &str,
) -> Vec<String> {
    let principal = tokens::object_id(client_id);
    let graph = GRAPH_AUDIENCES.contains(&resource);
    let (resource_id, defined): (String, Vec<(String, String)>) = if graph {
        let defined = GRAPH_ROLES
            .iter()
            .map(|(value, id)| ((*id).to_string(), (*value).to_string()))
            .collect();
        (graph_principal_id(), defined)
    } else {
        let Some(app) = resource_application(host, sb, tenant, resource) else {
            return Vec::new();
        };
        let defined = app.settings["appRoles"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["isEnabled"] != false)
            .filter_map(|r| Some((r["id"].as_str()?.into(), r["value"].as_str()?.into())))
            .collect();
        (tokens::object_id(&app.id), defined)
    };
    assignments(host)
        .list(sb, &format!("{resource_id}/"))
        .into_iter()
        .filter(|(_, a)| a.principal_id == principal)
        .filter_map(|(_, a)| {
            defined
                .iter()
                .find(|(id, _)| *id == a.app_role_id)
                .map(|d| d.1.clone())
        })
        .collect()
}

fn satisfies(held: &str, needed: &str) -> bool {
    if held == needed {
        return true;
    }
    let Some(kind) = needed.strip_suffix(".Read.All") else {
        return false;
    };
    held == format!("{kind}.ReadWrite.All") || held == "Directory.Read.All"
}

/// Judges a Graph application permission. As with Azure RBAC, a sandbox where no Graph
/// permission has been granted to anyone is not modelled, so that the first one can be.
pub(crate) fn evaluate(host: &Host, sb: &SandboxId, who: &Principal, needed: &str) -> Decision {
    let grants = assignments(host).list(sb, &format!("{}/", graph_principal_id()));
    if grants.is_empty() {
        return Decision::Allow {
            matched: vec!["no Graph app role assignments (Graph is not modelled)".into()],
        };
    }
    let deny = |reason: String| Decision::Deny {
        reason,
        matched: vec![],
    };
    if who.claims.get("scp").is_some_and(Value::is_string) {
        return deny(format!(
            "{needed}: MCLE judges application permissions only, not delegated ones"
        ));
    }
    let enabled = principals(host)
        .get(sb, &who.id)
        .is_none_or(|p| p.account_enabled);
    let held = grants.iter().filter(|(_, a)| a.principal_id == who.id);
    let matched: Vec<String> = held
        .filter_map(|(_, a)| {
            GRAPH_ROLES
                .iter()
                .find(|(value, id)| *id == a.app_role_id && satisfies(value, needed))
                .map(|r| r.0.to_string())
        })
        .collect();
    if enabled && !matched.is_empty() {
        Decision::Allow { matched }
    } else {
        deny(format!("no app role assignment grants {needed}"))
    }
}
