//! The asset types, and how each is read: through its service's list operation, as the caller.

use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    Body, CallTarget, CloudError, CloudId, Host, InternalCall, RequestContext, ResourceId, Scope,
};
use serde_json::{json, Map, Value};

/// The most pages read of one list.
const MAX_PAGES: usize = 100;

pub(crate) struct Type {
    pub asset_type: &'static str,
    service: &'static str,
    op: &'static str,
    path: &'static [(&'static str, &'static str)],
    /// The member of the answer that holds the resources, or the scopes of an aggregated list.
    items: &'static str,
    aggregated: bool,
    /// The query parameter that names the project, where the path does not.
    project_query: bool,
    /// What the asset name ends with, made from the resource; `None` takes its `name` whole.
    under: Option<&'static str>,
}

const PROJECT: &str = "{project}";

macro_rules! of {
    ($asset:literal, $service:literal, $op:literal, $path:expr, $items:literal) => {
        Type {
            asset_type: $asset,
            service: $service,
            op: $op,
            path: $path,
            items: $items,
            aggregated: false,
            project_query: false,
            under: None,
        }
    };
}

const ANY_LOCATION: &[(&str, &str)] = &[("projectsId", PROJECT), ("locationsId", "-")];
const COMPUTE: &[(&str, &str)] = &[("project", PROJECT)];

pub(crate) const TYPES: &[Type] = &[
    of!(
        "pubsub.googleapis.com/Topic",
        "pubsub",
        "projects.topics.list",
        &[("projectsId", PROJECT)],
        "topics"
    ),
    of!(
        "pubsub.googleapis.com/Subscription",
        "pubsub",
        "projects.subscriptions.list",
        &[("projectsId", PROJECT)],
        "subscriptions"
    ),
    Type {
        project_query: true,
        under: Some(""),
        ..of!(
            "storage.googleapis.com/Bucket",
            "storage",
            "buckets.list",
            &[],
            "items"
        )
    },
    of!(
        "secretmanager.googleapis.com/Secret",
        "secretmanager",
        "projects.secrets.list",
        &[("projectsId", PROJECT)],
        "secrets"
    ),
    Type {
        under: Some("projects/{project}/serviceAccounts"),
        ..of!(
            "iam.googleapis.com/ServiceAccount",
            "iam",
            "projects.serviceAccounts.list",
            &[("projectsId", PROJECT)],
            "accounts"
        )
    },
    Type {
        under: Some("projects/{project}/global/networks"),
        ..of!(
            "compute.googleapis.com/Network",
            "compute",
            "networks.list",
            COMPUTE,
            "items"
        )
    },
    Type {
        under: Some("projects/{project}/global/firewalls"),
        ..of!(
            "compute.googleapis.com/Firewall",
            "compute",
            "firewalls.list",
            COMPUTE,
            "items"
        )
    },
    Type {
        aggregated: true,
        under: Some("projects/{project}/{scope}/subnetworks"),
        ..of!(
            "compute.googleapis.com/Subnetwork",
            "compute",
            "subnetworks.aggregatedList",
            COMPUTE,
            "subnetworks"
        )
    },
    Type {
        aggregated: true,
        under: Some("projects/{project}/{scope}/addresses"),
        ..of!(
            "compute.googleapis.com/Address",
            "compute",
            "addresses.aggregatedList",
            COMPUTE,
            "addresses"
        )
    },
    Type {
        aggregated: true,
        under: Some("projects/{project}/{scope}/instances"),
        ..of!(
            "compute.googleapis.com/Instance",
            "compute",
            "instances.aggregatedList",
            COMPUTE,
            "instances"
        )
    },
    Type {
        aggregated: true,
        under: Some("projects/{project}/{scope}/disks"),
        ..of!(
            "compute.googleapis.com/Disk",
            "compute",
            "disks.aggregatedList",
            COMPUTE,
            "disks"
        )
    },
    Type {
        under: Some("projects/{project}/managedZones"),
        ..of!(
            "dns.googleapis.com/ManagedZone",
            "dns",
            "managedZones.list",
            COMPUTE,
            "managedZones"
        )
    },
    Type {
        under: Some("projects/{project}/datasets"),
        ..of!(
            "bigquery.googleapis.com/Dataset",
            "bigquery",
            "datasets.list",
            &[("projectsId", PROJECT)],
            "datasets"
        )
    },
    of!(
        "file.googleapis.com/Instance",
        "file",
        "projects.locations.instances.list",
        ANY_LOCATION,
        "instances"
    ),
    of!(
        "batch.googleapis.com/Job",
        "batch",
        "projects.locations.jobs.list",
        ANY_LOCATION,
        "jobs"
    ),
    of!(
        "privateca.googleapis.com/CaPool",
        "privateca",
        "projects.locations.caPools.list",
        ANY_LOCATION,
        "caPools"
    ),
    of!(
        "servicedirectory.googleapis.com/Namespace",
        "servicedirectory",
        "projects.locations.namespaces.list",
        ANY_LOCATION,
        "namespaces"
    ),
];

pub(crate) struct Asset {
    pub name: String,
    asset_type: &'static str,
    location: String,
    data: Value,
}

impl Asset {
    /// As `searchAllResources` shows it.
    pub fn result(&self, number: &str) -> Value {
        let d = &self.data;
        let mut out = Map::new();
        let mut put = |k: &str, v: Value| {
            if !v.is_null() && v != "" {
                out.insert(k.into(), v);
            }
        };
        put("name", json!(self.name));
        put("assetType", json!(self.asset_type));
        put("project", json!(format!("projects/{number}")));
        let short = self.name.rsplit('/').next().unwrap_or_default();
        let shown = ["displayName", "friendlyName"]
            .iter()
            .find_map(|k| d[*k].as_str())
            .unwrap_or(short);
        put("displayName", json!(shown));
        put("description", d["description"].clone());
        put("location", json!(self.location));
        put("labels", d["labels"].clone());
        put("networkTags", d["tags"]["items"].clone());
        // Compute answers a state as `status`.
        let state = [&d["state"], &d["status"], &d["status"]["state"]]
            .into_iter()
            .find(|v| v.is_string());
        put("state", state.cloned().unwrap_or_default());
        for (to, from) in [
            (
                "createTime",
                ["createTime", "creationTimestamp", "timeCreated"],
            ),
            ("updateTime", ["updateTime", "updated", "updateTime"]),
        ] {
            let time = from.iter().find_map(|k| d[*k].as_str());
            put(to, time.map_or(Value::Null, |t| json!(t)));
        }
        put(
            "parentFullResourceName",
            json!(format!(
                "//cloudresourcemanager.googleapis.com/projects/{number}"
            )),
        );
        put(
            "parentAssetType",
            json!("cloudresourcemanager.googleapis.com/Project"),
        );
        Value::Object(out)
    }

    /// As `assets.list` shows it.
    pub fn listed(&self, number: &str, resource: bool) -> Value {
        let mut out = json!({
            "name": self.name,
            "assetType": self.asset_type,
            "ancestors": [format!("projects/{number}")],
        });
        if resource {
            let version = match self.asset_type.starts_with("bigquery.") {
                true => "v2",
                false => "v1",
            };
            out["resource"] = json!({
                "version": version,
                "discoveryName": self.asset_type.rsplit('/').next(),
                "parent": format!("//cloudresourcemanager.googleapis.com/projects/{number}"),
                "location": self.location,
                "data": self.data,
            });
        }
        out
    }
}

/// `…/zones/us-central1-a` and `projects/p/locations/l/…` name where a resource is.
fn location(data: &Value, scope: &str) -> String {
    if let Some((_, at)) = scope.split_once('/') {
        return at.to_string();
    }
    if let Some(at) = data["location"].as_str() {
        return at.to_lowercase();
    }
    let name = data["name"].as_str().unwrap_or_default();
    match name.split_once("/locations/") {
        Some((_, rest)) => rest.split('/').next().unwrap_or_default().to_string(),
        None => "global".into(),
    }
}

fn asset(kind: &Type, project: &str, scope: &str, data: Value) -> Option<Asset> {
    // The last part of a resource's own name, or what else identifies it.
    let id = match kind.asset_type {
        "iam.googleapis.com/ServiceAccount" => data["uniqueId"].as_str(),
        "bigquery.googleapis.com/Dataset" => data["datasetReference"]["datasetId"].as_str(),
        "dns.googleapis.com/ManagedZone" => data["id"].as_str().or_else(|| data["name"].as_str()),
        _ => data["name"].as_str(),
    }?;
    let host = kind.asset_type.split('/').next().unwrap_or_default();
    let path = match kind.under {
        None | Some("") => id.to_string(),
        Some(under) => format!(
            "{}/{id}",
            under
                .replace("{project}", project)
                .replace("{scope}", scope)
        ),
    };
    Some(Asset {
        name: format!("//{host}/{path}"),
        asset_type: kind.asset_type,
        location: location(&data, scope),
        data,
    })
}

fn answer(body: &Body) -> Value {
    match body {
        Body::Json(v) => v.clone(),
        Body::Text { data, .. } => serde_json::from_str(data).unwrap_or_default(),
        Body::Bytes { data, .. } => serde_json::from_slice(data).unwrap_or_default(),
        Body::Empty => Value::Null,
    }
}

/// Every resource of `kind` in `project`.
pub(crate) async fn list(
    host: &Host,
    ctx: &RequestContext,
    project: &str,
    kind: &Type,
) -> Result<Vec<Asset>, CloudError> {
    let mut out = Vec::new();
    let mut token = String::new();
    for _ in 0..MAX_PAGES {
        let mut query = Vec::new();
        if kind.project_query {
            query.push(("project".to_string(), project.to_string()));
        }
        if !token.is_empty() {
            query.push(("pageToken".to_string(), token.clone()));
        }
        let call = InternalCall {
            cloud: CloudId::GCP,
            target: CallTarget::Op {
                service: kind.service.into(),
                op: kind.op.into(),
                path_params: kind
                    .path
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.replace(PROJECT, project)))
                    .collect(),
            },
            sandbox: ctx.sandbox.clone(),
            principal: ctx.principal.clone(),
            scope: Scope::Gcp {
                project: project.to_string(),
                location: "global".into(),
            },
            query,
            headers: Vec::new(),
            body: Value::Null,
            raw: Default::default(),
            origin: ResourceId::GcpName {
                service: Some("cloudasset.googleapis.com".into()),
                path: format!("projects/{project}"),
            },
            depth: 1,
        };
        let body = match host.invoker()?.call(call).await {
            Ok(done) => answer(&done.body),
            // A build without the service holds none of its resources.
            Err(e) if e.kind == ErrorKind::NotImplemented => return Ok(out),
            Err(e) => return Err(e),
        };
        match kind.aggregated {
            false => out.extend(
                body[kind.items]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|d| asset(kind, project, "", d.clone())),
            ),
            true => {
                for (scope, held) in body["items"].as_object().into_iter().flatten() {
                    out.extend(
                        held[kind.items]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|d| asset(kind, project, scope, d.clone())),
                    );
                }
            }
        }
        match body["nextPageToken"].as_str() {
            Some(next) if !next.is_empty() => token = next.to_string(),
            _ => return Ok(out),
        }
    }
    Ok(out)
}
