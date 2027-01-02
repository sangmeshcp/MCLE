//! The resource types, and how each is read: compartments are found from the shared records of
//! OCID resources, and each is then listed through its service, as the caller.

use crate::query::Query;
use mcle_cloud_oci::ocid::invalid;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    Body, CallTarget, CloudError, CloudId, Host, InternalCall, RequestContext, ResourceId, Scope,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;

struct Type {
    name: &'static str,
    service: &'static str,
    op: &'static str,
    /// The type segment of its OCIDs.
    ocid: &'static str,
}

const fn of(
    name: &'static str,
    service: &'static str,
    op: &'static str,
    ocid: &'static str,
) -> Type {
    Type {
        name,
        service,
        op,
        ocid,
    }
}

const TYPES: [Type; 14] = [
    of("Vcn", "core", "ListVcns", "vcn"),
    of("Subnet", "core", "ListSubnets", "subnet"),
    of("Instance", "core", "ListInstances", "instance"),
    of("Volume", "core", "ListVolumes", "volume"),
    of(
        "FunctionsApplication",
        "functions",
        "ListApplications",
        "fnapp",
    ),
    of("Stream", "streaming", "ListStreams", "stream"),
    of("Vault", "kms", "ListVaults", "vault"),
    of("OnsTopic", "ons", "ListTopics", "onstopic"),
    of("LogGroup", "logging", "ListLogGroups", "loggroup"),
    of(
        "ClustersCluster",
        "containerengine",
        "ListClusters",
        "cluster",
    ),
    of(
        "LoadBalancer",
        "loadbalancer",
        "ListLoadBalancers",
        "loadbalancer",
    ),
    of(
        "AutonomousDatabase",
        "database",
        "ListAutonomousDatabases",
        "autonomousdatabase",
    ),
    of("FileSystem", "filestorage", "ListFileSystems", "filesystem"),
    of(
        "MountTarget",
        "filestorage",
        "ListMountTargets",
        "mounttarget",
    ),
];

/// The most pages read of one list.
const MAX_PAGES: usize = 100;

fn answer(body: &Body) -> Value {
    match body {
        Body::Json(v) => v.clone(),
        Body::Text { data, .. } => serde_json::from_str(data).unwrap_or_default(),
        Body::Bytes { data, .. } => serde_json::from_slice(data).unwrap_or_default(),
        Body::Empty => Value::Null,
    }
}

fn summary(kind: &Type, item: &Value) -> Value {
    let name = ["displayName", "name"]
        .iter()
        .find_map(|k| item[*k].as_str());
    let mut out = json!({
        "resourceType": kind.name,
        "identifier": item["id"],
        "compartmentId": item["compartmentId"],
        "timeCreated": item["timeCreated"],
        "displayName": name,
        "availabilityDomain": item["availabilityDomain"],
        "lifecycleState": item["lifecycleState"],
        "freeformTags": item["freeformTags"],
        "definedTags": item["definedTags"],
        "systemTags": item["systemTags"],
        "additionalDetails": {},
    });
    if let Some(o) = out.as_object_mut() {
        o.retain(|_, v| !v.is_null());
    }
    out
}

/// The caller's scope, moved to the compartment being listed, which is what is judged.
fn within(scope: &Scope, query: &[(String, String)]) -> Scope {
    let mut scope = scope.clone();
    if let (Scope::Oci { compartment, .. }, Some((_, listed))) = (&mut scope, query.first()) {
        compartment.clone_from(listed);
    }
    scope
}

/// One list of a compartment, all its pages; nothing where the caller may not see it.
async fn list(
    host: &Host,
    ctx: &RequestContext,
    kind: &Type,
    mut query: Vec<(String, String)>,
) -> Result<Vec<Value>, CloudError> {
    let mut out = Vec::new();
    let fixed = query.len();
    for _ in 0..MAX_PAGES {
        let call = InternalCall {
            cloud: CloudId::OCI,
            target: CallTarget::Op {
                service: kind.service.into(),
                op: kind.op.into(),
                path_params: Vec::new(),
            },
            sandbox: ctx.sandbox.clone(),
            principal: ctx.principal.clone(),
            scope: within(&ctx.scope, &query),
            query: query.clone(),
            headers: Vec::new(),
            body: Value::Null,
            raw: Default::default(),
            origin: ResourceId::Ocid {
                resource_type: "search".into(),
                realm: "oc1".into(),
                region: String::new(),
                future: None,
                unique: String::new(),
            },
            depth: 1,
        };
        let done = match host.invoker()?.call(call).await {
            Ok(done) => done,
            // Not allowed to list there, or the build holds no such service.
            Err(e)
                if matches!(
                    e.kind,
                    ErrorKind::NotFound | ErrorKind::AccessDenied | ErrorKind::NotImplemented
                ) =>
            {
                return Ok(out)
            }
            Err(e) => return Err(e),
        };
        let body = answer(&done.body);
        let items = body.as_array().or_else(|| body["items"].as_array());
        out.extend(items.into_iter().flatten().cloned());
        let next = done
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("opc-next-page"));
        match next {
            Some((_, token)) => {
                query.truncate(fixed);
                query.push(("page".into(), token.clone()));
            }
            None => break,
        }
    }
    Ok(out)
}

pub(crate) async fn search(
    host: &Host,
    ctx: &RequestContext,
    wanted: &Query,
) -> Result<Vec<Value>, CloudError> {
    if let Some(unknown) = wanted
        .types
        .iter()
        .find(|w| !TYPES.iter().any(|t| t.name.eq_ignore_ascii_case(w)))
    {
        return Err(invalid(format!("MCLE does not search {unknown} resources")));
    }
    let engine = CrudEngine::new(host);
    let mut out = Vec::new();
    for kind in TYPES
        .iter()
        .filter(|t| wanted.types.is_empty() || wanted.types.contains(&t.name.to_ascii_lowercase()))
    {
        // Each compartment holding one, with its availability domain where it has one.
        let places: BTreeSet<(String, String)> = engine
            .list(&ctx.sandbox, &format!("oci.{}", kind.ocid), "")
            .into_iter()
            .map(|r| {
                let domain = match kind.service {
                    "filestorage" => r.body["availabilityDomain"].as_str(),
                    _ => None,
                };
                (r.parent, domain.unwrap_or_default().to_string())
            })
            .collect();
        for (compartment, domain) in places {
            let mut query = vec![("compartmentId".to_string(), compartment)];
            if !domain.is_empty() {
                query.push(("availabilityDomain".into(), domain));
            }
            let items = list(host, ctx, kind, query).await?;
            out.extend(items.iter().map(|i| summary(kind, i)));
        }
    }
    Ok(out)
}
