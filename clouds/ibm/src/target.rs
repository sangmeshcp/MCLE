//! What MCLE knows about the resource a request names, in the terms IBM Cloud access policies
//! and context-based restrictions use.

use crate::records::{self, crn_instance};
use mcle_sdk::{AuthzRequest, Host, SandboxId, Scope, Store};
use serde_json::Value;

/// `None` means MCLE cannot tell, which is not the same as "has none".
#[derive(Debug, Default)]
pub struct Target {
    pub service: String,
    pub instance: Option<String>,
    pub resource_type: Option<String>,
    pub resource: Option<String>,
    pub region: Option<String>,
    pub resource_group: Option<String>,
}

fn text(v: &Value, field: &str) -> Option<String> {
    v[field]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Record kinds that resources of `service` named by a single id are kept under.
fn kinds(service: &str, kind: &str) -> &'static [&'static str] {
    match (service, kind) {
        ("cloud-object-storage", _) => &["cos.bucket"],
        ("kms", "keyrings") => &["kms.key_ring"],
        ("kms", _) => &["kms.key"],
        ("secrets-manager", "secret-group") => &["sm.secret_group"],
        ("secrets-manager", _) => &["sm.secret"],
        ("resource-controller", "key") => &["resource-key"],
        _ => &[],
    }
}

/// The policy `resourceType` of an action on a single resource, where IBM's name is known.
fn type_of(service: &str, kind: &str) -> Option<&'static str> {
    Some(match (service, kind) {
        ("cloud-object-storage", "bucket" | "object") => "bucket",
        ("kms", "secrets" | "registrations") => "key",
        ("secrets-manager", "secret-group") => "secret-group",
        ("secrets-manager", k) if k.starts_with("secret") => "secret",
        ("container-registry", "namespace") => "namespace",
        _ => return None,
    })
}

pub fn of(host: &Host, sb: &SandboxId, req: &AuthzRequest) -> Target {
    let mut parts = req.action.split('.');
    let service = parts.next().unwrap_or_default();
    let kind = parts.next().unwrap_or_default();
    let mut t = Target {
        service: service.to_string(),
        ..Target::default()
    };
    let store: Store<Value> = Store::new(host.state.clone(), records::NS);
    let record = |key: &str, id: &str| store.get(sb, &format!("{key}/{id}"));
    // Secrets are kept under their instance, which the request does not name.
    let find = |key: &str, id: &str| {
        record(key, id).or_else(|| {
            let tail = format!("/{id}");
            let all = store.list(sb, &format!("{key}/"));
            all.into_iter()
                .find(|(k, _)| k.ends_with(&tail))
                .map(|(_, v)| v)
        })
    };
    let scope = req.scope.to_string();
    match req.resource.as_deref().filter(|r| *r != scope) {
        // A new resource goes where the request says.
        None => {
            if let (
                "create",
                Scope::Ibm {
                    resource_group,
                    region,
                    ..
                },
            ) = (
                req.action.rsplit('.').next().unwrap_or_default(),
                &req.scope,
            ) {
                t.resource_group = Some(resource_group.clone());
                t.region = Some(region.clone());
            }
        }
        // `instances/{guid}/environments/{id}`: the path names the instance.
        Some(r)
            if ["instances/", "projects/", "deployments/"]
                .iter()
                .any(|p| r.starts_with(p)) =>
        {
            let segs: Vec<&str> = r.split('/').collect();
            t.instance = segs.get(1).map(|i| crn_instance(i).to_string());
            if segs.len() >= 4 && segs.len().is_multiple_of(2) {
                let collection = segs[segs.len() - 2];
                t.resource_type = Some(collection.trim_end_matches('s').to_string());
                t.resource = segs.last().map(|s| s.to_string());
            }
        }
        Some(r) => {
            let id = crn_instance(r);
            t.resource = Some(id.to_string());
            t.resource_type = type_of(service, kind).map(str::to_string);
            if record(records::RESOURCE_INSTANCE.key, id).is_some() {
                t.instance = Some(id.to_string());
            } else if let Some(found) = kinds(service, kind).iter().find_map(|k| find(k, id)) {
                t.instance = text(&found, "_instance").or_else(|| {
                    text(&found, "resource_instance_id").map(|c| crn_instance(&c).to_string())
                });
                t.resource_group = text(&found, "resource_group_id");
                // `us-south-standard` is a region and a storage class.
                t.region = text(&found, "location_constraint")
                    .and_then(|l| l.rsplit_once('-').map(|(region, _)| region.to_string()));
            }
            if service == "resource-controller" && kind == "group" {
                t.resource_type = Some("resource-group".into());
                t.resource_group = Some(id.to_string());
            }
        }
    }
    if let Some(i) = t
        .instance
        .as_deref()
        .and_then(|i| record(records::RESOURCE_INSTANCE.key, i))
    {
        t.resource_group = t.resource_group.or_else(|| text(&i, "resource_group_id"));
        t.region = t.region.or_else(|| text(&i, "region_id"));
    }
    t
}

/// `*` and `?`, as `stringMatch` uses them.
fn glob(pattern: &[u8], value: &[u8]) -> bool {
    match pattern.split_first() {
        None => value.is_empty(),
        Some((b'*', rest)) => (0..=value.len()).any(|i| glob(rest, &value[i..])),
        Some((&c, rest)) => value
            .split_first()
            .is_some_and(|(&v, tail)| (c == b'?' || c == v) && glob(rest, tail)),
    }
}

impl Target {
    /// Whether one resource attribute of a policy holds; `None` when MCLE cannot judge it.
    pub fn holds(&self, account: &str, attribute: &Value) -> Option<bool> {
        let actual = match attribute["name"].as_str()? {
            "accountId" if account.is_empty() => return Some(true),
            "accountId" => Some(account),
            "serviceName" => Some(self.service.as_str()),
            "serviceInstance" => self.instance.as_deref(),
            "resourceType" => self.resource_type.as_deref(),
            "resource" => self.resource.as_deref(),
            "region" => self.region.as_deref(),
            "resourceGroupId" => self.resource_group.as_deref(),
            _ => return None,
        }?;
        let value = attribute["value"].as_str()?;
        match attribute["operator"].as_str().unwrap_or("stringEquals") {
            "stringEquals" => Some(actual == value),
            "stringMatch" => Some(glob(value.as_bytes(), actual.as_bytes())),
            _ => None,
        }
    }
}
