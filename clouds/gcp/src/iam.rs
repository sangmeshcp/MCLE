//! GCP IAM allow policies on any resource, predefined roles and their evaluation
//! (DESIGN.md §9.3). Shared by services exposing `getIamPolicy`/`setIamPolicy` and the evaluator.
//!
//! Policies are keyed by full resource name (`projects/p`, `projects/p/secrets/s`). A request is
//! allowed when a binding on the resource or any ancestor grants the caller a role containing the
//! permission. A sandbox with no policies set is treated as "IAM not modelled" and allows all.

use mcle_sdk::{
    AuthzEvaluator, AuthzRequest, CloudError, CloudId, Decision, Host, OpInput, OpOutput,
    PolicySet, RequestContext, SandboxId, Scope, Store,
};
use serde_json::{json, Value};

pub const NS: &str = "gcp-iam-policies";

fn store(host: &Host) -> Store<Value> {
    Store::new(host.state.clone(), NS)
}

/// The policy on `resource`, or an empty version-1 policy.
pub fn get_policy(host: &Host, sb: &SandboxId, resource: &str) -> Value {
    store(host)
        .get(sb, resource)
        .unwrap_or_else(|| json!({"version": 1, "etag": "ACAB"}))
}

/// Replaces the policy on `resource`. A non-empty `etag` that does not match the stored one is
/// rejected as a concurrent modification.
pub fn set_policy(
    host: &Host,
    sb: &SandboxId,
    resource: &str,
    mut policy: Value,
) -> Result<Value, CloudError> {
    let current = get_policy(host, sb, resource);
    if let Some(etag) = policy
        .get("etag")
        .and_then(Value::as_str)
        .filter(|e| !e.is_empty())
    {
        if current.get("etag").and_then(Value::as_str) != Some(etag) {
            return Err(CloudError::new(mcle_sdk::error::ErrorKind::Conflict, "There were concurrent policy changes. Please retry the whole read-modify-write with exponential backoff.")
                .with_code("ABORTED"));
        }
    }
    use base64::Engine;
    let etag = base64::engine::general_purpose::STANDARD.encode(host.ids.alnum(8));
    policy["etag"] = json!(etag);
    if policy.get("version").is_none() {
        policy["version"] = json!(1);
    }
    if let Some(o) = policy.as_object_mut() {
        o.retain(|k, _| matches!(k.as_str(), "version" | "etag" | "bindings" | "auditConfigs"));
    }
    store(host).put(sb, resource, &policy)?;
    Ok(policy)
}

/// Permissions of a predefined role (abbreviated; wildcards allowed).
fn role_permissions(role: &str) -> &'static [&'static str] {
    match role {
        "roles/owner" => &["*"],
        "roles/editor" => &["*"],
        "roles/viewer" => &["*.get", "*.list", "*.getIamPolicy"],
        "roles/secretmanager.admin" => &["secretmanager.*"],
        "roles/secretmanager.secretAccessor" => &["secretmanager.versions.access"],
        "roles/secretmanager.viewer" => &[
            "secretmanager.*.get",
            "secretmanager.*.list",
            "secretmanager.locations.*",
        ],
        "roles/secretmanager.secretVersionAdder" => &["secretmanager.versions.add"],
        "roles/secretmanager.secretVersionManager" => &["secretmanager.versions.*"],
        "roles/iam.serviceAccountAdmin" => &["iam.serviceAccounts.*"],
        "roles/iam.serviceAccountUser" => &[
            "iam.serviceAccounts.actAs",
            "iam.serviceAccounts.get",
            "iam.serviceAccounts.list",
        ],
        "roles/iam.serviceAccountTokenCreator" => &[
            "iam.serviceAccounts.getAccessToken",
            "iam.serviceAccounts.signBlob",
            "iam.serviceAccounts.signJwt",
            "iam.serviceAccounts.getOpenIdToken",
            "iam.serviceAccounts.implicitDelegation",
        ],
        "roles/iam.serviceAccountKeyAdmin" => &[
            "iam.serviceAccountKeys.*",
            "iam.serviceAccounts.get",
            "iam.serviceAccounts.list",
        ],
        "roles/resourcemanager.projectIamAdmin" => &[
            "resourcemanager.projects.getIamPolicy",
            "resourcemanager.projects.setIamPolicy",
        ],
        "roles/storage.admin" => &["storage.*"],
        "roles/storage.objectViewer" => &["storage.objects.get", "storage.objects.list"],
        "roles/storage.objectAdmin" => &["storage.objects.*"],
        "roles/pubsub.publisher" => &["pubsub.topics.publish"],
        "roles/pubsub.subscriber" => &[
            "pubsub.subscriptions.consume",
            "pubsub.topics.attachSubscription",
        ],
        _ => &[],
    }
}

fn glob(pattern: &str, value: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == value;
    }
    let mut rest = value;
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

/// Whether `role` includes `permission`. Editor excludes IAM policy changes, as in GCP.
pub fn grants(role: &str, permission: &str) -> bool {
    if role == "roles/editor" && permission.ends_with(".setIamPolicy") {
        return false;
    }
    role_permissions(role).iter().any(|p| glob(p, permission))
}

/// `resource` and its ancestors: `projects/p/secrets/s` → [`projects/p/secrets/s`, `projects/p`].
pub fn lineage(resource: &str) -> Vec<String> {
    let segs: Vec<&str> = resource.split('/').collect();
    (1..=segs.len() / 2)
        .rev()
        .map(|n| segs[..n * 2].join("/"))
        .collect()
}

pub struct GcpEvaluator {
    host: Host,
}

impl GcpEvaluator {
    pub fn new(host: &Host) -> Self {
        GcpEvaluator { host: host.clone() }
    }
}

/// Whether IAM is modelled in sandbox `sb` (any policy set).
pub fn modelled(host: &Host, sb: &SandboxId) -> bool {
    !store(host).list(sb, "").is_empty()
}

/// Bindings on `resource` or its ancestors granting `member` the `permission`, as `"<name>: <role>"`.
pub fn granted(
    host: &Host,
    sb: &SandboxId,
    member: &str,
    resource: &str,
    permission: &str,
) -> Vec<String> {
    let mut matched = Vec::new();
    for name in lineage(resource) {
        let policy = get_policy(host, sb, &name);
        for b in policy
            .get("bindings")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let role = b.get("role").and_then(Value::as_str).unwrap_or_default();
            let hit = b
                .get("members")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|m| {
                    m == member
                        || m == "allUsers"
                        || (m == "allAuthenticatedUsers" && member != "allUsers")
                });
            if hit && grants(role, permission) {
                matched.push(format!("{name}: {role}"));
            }
        }
    }
    matched
}

/// Full resource name from discovery path params: `projectsId=p, secretsId=s` →
/// `projects/p/secrets/s`; a `resource` param (Resource Manager v1) is a project id.
pub fn resource_name(input: &OpInput) -> String {
    if let Some(r) = input.param("resource") {
        return if r.contains('/') {
            r.to_string()
        } else {
            format!("projects/{r}")
        };
    }
    input
        .path_params
        .iter()
        .map(|(k, v)| format!("{}/{v}", k.trim_end_matches("Id")))
        .collect::<Vec<_>>()
        .join("/")
}

/// Serves `*.getIamPolicy`, `*.setIamPolicy` and `*.testIamPermissions` on `resource`;
/// `None` for any other operation.
pub fn serve_policy_op(
    host: &Host,
    ctx: &RequestContext,
    op: &str,
    resource: &str,
    input: &OpInput,
) -> Option<Result<OpOutput, CloudError>> {
    let sb = &ctx.sandbox;
    Some(if op.ends_with(".getIamPolicy") {
        Ok(OpOutput::json(get_policy(host, sb, resource)))
    } else if op.ends_with(".setIamPolicy") {
        let policy = input
            .body
            .get("policy")
            .cloned()
            .unwrap_or_else(|| json!({}));
        set_policy(host, sb, resource, policy).map(OpOutput::json)
    } else if op.ends_with(".testIamPermissions") {
        let asked: Vec<&str> = input
            .body
            .get("permissions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let held: Vec<&str> = asked
            .into_iter()
            .filter(|p| {
                !modelled(host, sb) || !granted(host, sb, &ctx.principal.id, resource, p).is_empty()
            })
            .collect();
        Ok(OpOutput::json(if held.is_empty() {
            json!({})
        } else {
            json!({ "permissions": held })
        }))
    } else {
        return None;
    })
}

impl AuthzEvaluator for GcpEvaluator {
    fn cloud(&self) -> CloudId {
        CloudId::GCP
    }

    fn evaluate(&self, req: &AuthzRequest, _policies: &PolicySet) -> Decision {
        let sb = SandboxId(
            req.context
                .get("mcle:sandbox")
                .cloned()
                .unwrap_or_else(|| "default".into()),
        );
        if !modelled(&self.host, &sb) {
            return Decision::Allow {
                matched: vec!["no IAM policies (IAM not modelled)".into()],
            };
        }
        let resource = match (&req.resource, &req.scope) {
            (Some(r), _) if r.starts_with("projects/") => r.clone(),
            (_, Scope::Gcp { project, .. }) => format!("projects/{project}"),
            _ => String::new(),
        };
        let member = req.principal.id.as_str();
        let matched = granted(&self.host, &sb, member, &resource, &req.action);
        if matched.is_empty() {
            Decision::Deny {
                reason: format!("{member} lacks {} on {resource}", req.action),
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
    fn roles_and_lineage() {
        assert!(grants(
            "roles/secretmanager.secretAccessor",
            "secretmanager.versions.access"
        ));
        assert!(!grants(
            "roles/secretmanager.secretAccessor",
            "secretmanager.secrets.delete"
        ));
        assert!(grants("roles/viewer", "secretmanager.secrets.get"));
        assert!(!grants("roles/viewer", "secretmanager.secrets.create"));
        assert!(grants("roles/editor", "secretmanager.secrets.create"));
        assert!(!grants(
            "roles/editor",
            "resourcemanager.projects.setIamPolicy"
        ));
        assert_eq!(
            lineage("projects/p/secrets/s"),
            vec!["projects/p/secrets/s", "projects/p"]
        );
        assert_eq!(lineage("projects/p"), vec!["projects/p"]);
    }
}
