//! What MCLE knows about the resource a request names, in the terms IBM Cloud access policies
//! and context-based restrictions use.

use crate::records::{self, crn_instance};
use mcle_sdk::util::glob_match;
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

/// The record kind of Kubernetes Service clusters, keyed by cluster id.
pub const CLUSTER_KIND: &str = "containers.cluster";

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
    // Records an instance owns are keyed "{instance}/{id}", and the request does not say which
    // instance it means, so an id that two of them hold names neither. A create names a new
    // resource, which another instance's record says nothing about.
    let create = req.action.rsplit('.').next() == Some("create");
    let find = |key: &str, id: &str| {
        record(key, id).or_else(|| {
            let tail = format!("/{id}");
            let all = store.list(sb, &format!("{key}/")).into_iter();
            let mut found = all.filter(|(k, _)| !create && k.ends_with(&tail));
            let first = found.next()?;
            found.next().is_none().then_some(first.1)
        })
    };
    // A request names a cluster by its id or its name, and policies by its id.
    if service == "containers-kubernetes" {
        if let Some(named) = req.resource.as_deref().filter(|_| !create) {
            let cluster = record(CLUSTER_KIND, named).or_else(|| {
                let all = store.list(sb, &format!("{CLUSTER_KIND}/")).into_iter();
                all.map(|(_, v)| v).find(|c| c["name"] == named)
            });
            if let Some(c) = cluster {
                t.instance = text(&c, "id");
                t.resource = text(&c, "id");
                t.resource_type = Some("cluster".into());
                t.resource_group = text(&c, "resourceGroup");
                t.region = text(&c, "region");
                return t;
            }
        }
    }
    // `{host}/topics/{name}`: an Event Streams instance's own host starts with its id.
    if service == "messagehub" {
        if let Some((host, topic)) = req.resource.as_deref().map(|r| {
            r.split_once("/topics/")
                .map_or((r, None), |(host, topic)| (host, Some(topic)))
        }) {
            t.instance = host
                .split('.')
                .next()
                .filter(|l| l.len() == 36 && l.matches('-').count() == 4)
                .map(str::to_string);
            t.resource_type = topic.map(|_| "topic".to_string());
            t.resource = topic.map(str::to_string);
            if let Some(i) = t
                .instance
                .as_deref()
                .and_then(|i| record(records::RESOURCE_INSTANCE.key, i))
            {
                t.resource_group = text(&i, "resource_group_id");
                t.region = text(&i, "region_id");
            }
            return t;
        }
    }
    let scope = req.scope.to_string();
    match req.resource.as_deref().filter(|r| *r != scope) {
        // A new resource goes where the request says.
        None => {
            if let (
                true,
                Scope::Ibm {
                    resource_group,
                    region,
                    ..
                },
            ) = (create, &req.scope)
            {
                t.resource_group = Some(resource_group.clone());
                t.region = Some(region.clone());
            }
        }
        // A Cloud Logs endpoint names its instance in the host's first label.
        Some(r) if r.starts_with("logs-host/") => {
            t.instance = r["logs-host/".len()..]
                .split('.')
                .next()
                .filter(|l| l.len() == 36 && l.matches('-').count() == 4)
                .map(str::to_string);
        }
        // `deployments/{crn}/users/…`: a CRN holds a `/` of its own, so it is not split.
        Some(r) if r.starts_with("deployments/crn:") => {
            t.instance = Some(crn_instance(&r["deployments/".len()..]).to_string());
        }
        // `instances/{guid}/environments/{id}`: the path names the instance.
        Some(r)
            if ["instances/", "projects/", "deployments/"]
                .iter()
                .any(|p| r.starts_with(p)) =>
        {
            let segs: Vec<&str> = r.trim_end_matches("/toggle").split('/').collect();
            t.instance = segs.get(1).map(|i| crn_instance(i).to_string());
            if segs.len() >= 4 && segs.len().is_multiple_of(2) {
                let collection = segs[segs.len() - 2];
                t.resource_type = Some(match collection {
                    "properties" => "property".to_string(),
                    c => c.trim_end_matches('s').to_string(),
                });
                t.resource = segs.last().map(|s| s.to_string());
            }
        }
        Some(r) => {
            let id = crn_instance(r);
            t.resource = Some(id.to_string());
            t.resource_type = type_of(service, kind).map(str::to_string);
            let kinds = kinds(service, kind);
            if kinds.is_empty() && record(records::RESOURCE_INSTANCE.key, id).is_some() {
                t.instance = Some(id.to_string());
            } else if let Some(found) = kinds.iter().find_map(|k| find(k, id)) {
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
        // Cloud Databases actions are `databases.…`; policies name the deployment's own
        // service, such as `databases-for-postgresql`.
        if t.service == "databases" {
            t.service = text(&i, "resource_id").unwrap_or_else(|| t.service.clone());
        }
        t.resource_group = t.resource_group.or_else(|| text(&i, "resource_group_id"));
        t.region = t.region.or_else(|| text(&i, "region_id"));
    }
    t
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
            "stringMatch" => Some(glob_match(value, actual)),
            _ => None,
        }
    }
}
