//! Images, snapshots, instance groups, autoscalers and the load balancing chain: collections
//! that only differ in their defaults and in what they refer to.

use crate::{error, full_url, invalid_field, set, Coll, Compute, Scope, BASE};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Map, Value};

macro_rules! coll {
    ($api:literal, $scope:ident, $param:literal, $segment:literal, $kind:literal) => {
        Coll {
            api: $api,
            scope: Scope::$scope,
            param: $param,
            segment: $segment,
            kind: $kind,
        }
    };
}

pub(crate) const COLLS: &[Coll] = &[
    coll!("snapshots", Global, "snapshot", "snapshots", "snapshot"),
    coll!("images", Global, "image", "images", "image"),
    coll!(
        "healthChecks",
        Global,
        "healthCheck",
        "healthChecks",
        "healthCheck"
    ),
    coll!(
        "regionHealthChecks",
        Region,
        "healthCheck",
        "healthChecks",
        "healthCheck"
    ),
    coll!(
        "backendServices",
        Global,
        "backendService",
        "backendServices",
        "backendService"
    ),
    coll!(
        "regionBackendServices",
        Region,
        "backendService",
        "backendServices",
        "backendService"
    ),
    coll!("urlMaps", Global, "urlMap", "urlMaps", "urlMap"),
    coll!(
        "targetHttpProxies",
        Global,
        "targetHttpProxy",
        "targetHttpProxies",
        "targetHttpProxy"
    ),
    coll!(
        "targetHttpsProxies",
        Global,
        "targetHttpsProxy",
        "targetHttpsProxies",
        "targetHttpsProxy"
    ),
    coll!(
        "sslCertificates",
        Global,
        "sslCertificate",
        "sslCertificates",
        "sslCertificate"
    ),
    coll!(
        "globalForwardingRules",
        Global,
        "forwardingRule",
        "forwardingRules",
        "forwardingRule"
    ),
    coll!(
        "forwardingRules",
        Region,
        "forwardingRule",
        "forwardingRules",
        "forwardingRule"
    ),
    coll!("routes", Global, "route", "routes", "route"),
    coll!(
        "instanceGroups",
        Zone,
        "instanceGroup",
        "instanceGroups",
        "instanceGroup"
    ),
    coll!(
        "autoscalers",
        Zone,
        "autoscaler",
        "autoscalers",
        "autoscaler"
    ),
];

/// Fields that name another resource, with the collection a bare name belongs to.
const REFERENCES: [(&str, &str); 8] = [
    ("defaultService", "backendServices"),
    ("service", "backendServices"),
    ("urlMap", "urlMaps"),
    ("healthChecks", "healthChecks"),
    ("sslCertificates", "sslCertificates"),
    ("sourceDisk", "disks"),
    ("group", "instanceGroups"),
    ("backendService", "backendServices"),
];

/// Collections whose records MCLE holds, so a reference to a missing one is an error.
const HELD: [&str; 9] = [
    "backendServices",
    "urlMaps",
    "healthChecks",
    "sslCertificates",
    "disks",
    "instanceGroups",
    "targetHttpProxies",
    "targetHttpsProxies",
    "snapshots",
];

/// `full_url`, with a link to another of the API's hosts rewritten to the one in self links.
fn canonical(project: &str, scope: &str, segment: &str, value: &str) -> String {
    match value.find("/compute/v1/projects/") {
        Some(i) => format!("{BASE}{}", &value[i + "/compute/v1/".len()..]),
        None => full_url(project, scope, segment, value),
    }
}

fn each_reference(v: &mut Value, f: &mut impl FnMut(&str, &str, &mut String)) {
    match v {
        Value::Object(o) => {
            for (k, v) in o.iter_mut() {
                let known = REFERENCES.iter().find(|(field, _)| field == k);
                match (known, &mut *v) {
                    (Some((field, coll)), Value::String(s)) => f(field, coll, s),
                    (Some((field, coll)), Value::Array(a)) => {
                        for item in a {
                            match item {
                                Value::String(s) => f(field, coll, s),
                                other => each_reference(other, f),
                            }
                        }
                    }
                    _ => each_reference(v, f),
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| each_reference(v, f)),
        _ => {}
    }
}

impl Compute {
    /// Expands references to full URLs and refuses those to resources that do not exist.
    pub(crate) fn resolve_references(
        &self,
        ctx: &RequestContext,
        project: &str,
        loc: &str,
        body: &mut Map<String, Value>,
    ) -> Result<(), CloudError> {
        let mut value = Value::Object(std::mem::take(body));
        let mut missing = None;
        each_reference(&mut value, &mut |field, collection, s| {
            if s.is_empty() {
                return;
            }
            let scope = match collection {
                "disks" | "instanceGroups" => loc,
                _ if loc.starts_with("regions/") => loc,
                _ => "global",
            };
            *s = canonical(project, scope, collection, s);
            let key = s.strip_prefix(BASE).unwrap_or(s);
            let named = key.rsplit('/').nth(1).unwrap_or_default();
            if HELD.contains(&named) && !self.exists(ctx, key) && missing.is_none() {
                missing = Some((field.to_string(), key.to_string()));
            }
        });
        if let Value::Object(o) = value {
            *body = o;
        }
        // A proxy or forwarding rule names its target, which may be of several kinds.
        if let Some(target) = body.get("target").and_then(Value::as_str) {
            let url = canonical(project, "global", "targetHttpProxies", target);
            let key = url.trim_start_matches(BASE).to_string();
            if HELD.iter().any(|h| key.contains(&format!("/{h}/"))) && !self.exists(ctx, &key) {
                missing = Some(("target".into(), key));
            }
            body.insert("target".into(), json!(url));
        }
        match missing {
            Some((field, key)) => Err(error(
                ErrorKind::InvalidArgument,
                "invalid",
                format!("Invalid value for field 'resource.{field}': '{key}'. The referenced resource was not found"),
            )),
            None => Ok(()),
        }
    }

    fn exists(&self, ctx: &RequestContext, key: &str) -> bool {
        self.engine
            .list_all_with_id_prefix(&ctx.sandbox, key)
            .iter()
            .any(|r| r.id == key)
    }

    /// The self link of a resource that refers to `link`, which keeps it from being deleted.
    pub(crate) fn user_of(
        &self,
        ctx: &RequestContext,
        project: &str,
        link: &str,
    ) -> Option<String> {
        self.engine
            .list_all_with_id_prefix(&ctx.sandbox, &format!("projects/{project}/"))
            .into_iter()
            .filter(|r| r.resource_type != crate::OPERATION && r.resource_type != "snapshot")
            .find(|r| {
                let mut body = r.body.clone();
                let mut used = body["target"] == link;
                each_reference(&mut body, &mut |field, _, s| {
                    used |= field != "sourceDisk" && s == link;
                });
                used
            })
            .and_then(|r| r.body["selfLink"].as_str().map(str::to_string))
    }

    pub(crate) fn more_defaults(
        &self,
        ctx: &RequestContext,
        coll: &Coll,
        project: &str,
        loc: &str,
        body: &mut Map<String, Value>,
    ) -> Result<(), CloudError> {
        match coll.kind {
            "snapshot" => {
                let disk = body
                    .get("sourceDisk")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid_field("sourceDisk", "A source disk is required."))?;
                let url = canonical(project, loc, "disks", disk);
                let key = url.trim_start_matches(BASE).to_string();
                let size = self
                    .engine
                    .get(&ctx.sandbox, "disk", &key)
                    .map(|d| d.body["sizeGb"].clone())
                    .ok_or_else(|| {
                        error(
                            ErrorKind::NotFound,
                            "notFound",
                            format!("The resource '{key}' was not found"),
                        )
                    })?;
                body.insert("sourceDisk".into(), json!(url));
                body.insert("diskSizeGb".into(), size);
                body.insert("status".into(), json!("READY"));
                set(body, "storageBytes", json!("0"));
                set(body, "labelFingerprint", json!(self.fingerprint()));
            }
            "image" => {
                if !["sourceDisk", "sourceImage", "sourceSnapshot", "rawDisk"]
                    .iter()
                    .any(|k| body.contains_key(*k))
                {
                    return Err(invalid_field("sourceDisk", "A source is required."));
                }
                body.insert("status".into(), json!("READY"));
                set(body, "diskSizeGb", json!("10"));
                set(body, "sourceType", json!("RAW"));
                set(body, "labelFingerprint", json!(self.fingerprint()));
            }
            "healthCheck" => {
                set(body, "checkIntervalSec", json!(5));
                set(body, "timeoutSec", json!(5));
                set(body, "healthyThreshold", json!(2));
                set(body, "unhealthyThreshold", json!(2));
                let kind = [
                    ("httpHealthCheck", "HTTP"),
                    ("httpsHealthCheck", "HTTPS"),
                    ("tcpHealthCheck", "TCP"),
                    ("sslHealthCheck", "SSL"),
                    ("http2HealthCheck", "HTTP2"),
                    ("grpcHealthCheck", "GRPC"),
                ]
                .iter()
                .find(|(f, _)| body.contains_key(*f))
                .map(|(_, t)| *t);
                if let Some(kind) = kind {
                    set(body, "type", json!(kind));
                } else if !body.contains_key("type") {
                    return Err(invalid_field("type", "A health check type is required."));
                }
            }
            "backendService" => {
                set(body, "protocol", json!("HTTP"));
                set(body, "portName", json!("http"));
                set(body, "timeoutSec", json!(30));
                set(body, "loadBalancingScheme", json!("EXTERNAL"));
                set(body, "sessionAffinity", json!("NONE"));
                set(body, "fingerprint", json!(self.fingerprint()));
            }
            "urlMap" => set(body, "fingerprint", json!(self.fingerprint())),
            "forwardingRule" => {
                let n = self.host.ids.hex(2);
                let octet = u8::from_str_radix(&n, 16).unwrap_or(1);
                set(body, "IPAddress", json!(format!("34.117.0.{octet}")));
                set(body, "IPProtocol", json!("TCP"));
                set(body, "loadBalancingScheme", json!("EXTERNAL"));
                set(body, "fingerprint", json!(self.fingerprint()));
                set(body, "labelFingerprint", json!(self.fingerprint()));
            }
            "targetHttpProxy" | "targetHttpsProxy" => {
                if !body.contains_key("urlMap") {
                    return Err(invalid_field("urlMap", "A URL map is required."));
                }
                set(body, "fingerprint", json!(self.fingerprint()));
            }
            "sslCertificate" => {
                // The private key is write-only.
                body.remove("privateKey");
                if let Some(Value::Object(s)) = body.get_mut("selfManaged") {
                    s.remove("privateKey");
                }
                let kind = if body.contains_key("managed") {
                    "MANAGED"
                } else {
                    "SELF_MANAGED"
                };
                set(body, "type", json!(kind));
            }
            "route" => {
                set(body, "priority", json!(1000));
                if let Some(n) = body.get("network").and_then(Value::as_str) {
                    let u = full_url(project, "global", "networks", n);
                    body.insert("network".into(), json!(u));
                }
            }
            "instanceGroup" => {
                set(body, "size", json!(0));
                set(body, "fingerprint", json!(self.fingerprint()));
            }
            "autoscaler" => {
                body.insert("status".into(), json!("ACTIVE"));
            }
            _ => {}
        }
        Ok(())
    }

    /// The methods that only some of these collections have; `None` when `method` is generic.
    /// Every member of one of the service's backend groups counts as healthy: no probes are
    /// sent.
    fn health(
        &self,
        ctx: &RequestContext,
        coll: &Coll,
        project: &str,
        loc: &str,
        key: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let service = self.get(ctx, coll, key)?;
        let group = body["group"]
            .as_str()
            .filter(|g| !g.is_empty())
            .ok_or_else(|| invalid_field("group", "A backend group is required."))?;
        let group = full_url(project, loc, "instanceGroups", group);
        let backend = service.body["backends"]
            .as_array()
            .is_some_and(|b| b.iter().any(|b| b["group"] == group.as_str()));
        if !backend {
            return Err(invalid_field(
                "group",
                "The group is not a backend of this service.",
            ));
        }
        let port = service.body["port"].as_u64().unwrap_or(80);
        let members = self
            .engine
            .get(
                &ctx.sandbox,
                "instanceGroup",
                group.trim_start_matches(BASE),
            )
            .map(|r| r.body["_members"].clone())
            .unwrap_or_default();
        let health: Vec<Value> = members
            .as_array()
            .into_iter()
            .flatten()
            .map(|m| json!({"instance": m, "healthState": "HEALTHY", "port": port}))
            .collect();
        Ok(json!({"kind": "compute#backendServiceGroupHealth", "healthStatus": health}))
    }

    /// Records of one collection over every zone and region and the global scope.
    pub(crate) fn aggregated(
        &self,
        ctx: &RequestContext,
        coll: &Coll,
        project: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let filter = input.query("filter").unwrap_or_default();
        let name = match filter.split_whitespace().collect::<Vec<_>>().as_slice() {
            [] => None,
            ["name", "=" | "eq", v] => Some(v.trim_matches('"').to_string()),
            _ => {
                return Err(invalid_field(
                    "filter",
                    "Only a name filter is supported by this emulator.",
                ))
            }
        };
        let prefix = format!("projects/{project}/");
        let tail = format!("/{}/", coll.segment);
        let mut items = serde_json::Map::new();
        for record in self.engine.list(&ctx.sandbox, coll.kind, &prefix) {
            let Some(scope) = record
                .parent
                .strip_prefix(&prefix)
                .and_then(|p| p.strip_suffix(&tail))
            else {
                continue;
            };
            if name.as_deref().is_some_and(|n| n != record.name) {
                continue;
            }
            let scoped = items.entry(scope).or_insert_with(|| json!({}));
            if !scoped[coll.segment].is_array() {
                scoped[coll.segment] = json!([]);
            }
            if let Some(list) = scoped[coll.segment].as_array_mut() {
                list.push(crate::public(record.body));
            }
        }
        let id = format!("{prefix}aggregated/{}", coll.segment);
        Ok(json!({
            "kind": format!("compute#{}AggregatedList", coll.kind),
            "id": id,
            "items": items,
            "selfLink": format!("{BASE}{id}"),
        }))
    }

    pub(crate) fn more_methods(
        &self,
        ctx: &RequestContext,
        coll: &Coll,
        method: &str,
        input: &OpInput,
        key: &str,
    ) -> Option<Result<Value, CloudError>> {
        let project = input.param("project").unwrap_or_default();
        let loc = crate::location(input, coll.scope);
        let body = &input.body;
        Some(match method {
            "addInstances" | "removeInstances" | "setNamedPorts" | "listInstances" => {
                let rec = match self.get(ctx, coll, key) {
                    Ok(r) => r,
                    Err(e) => return Some(Err(e)),
                };
                let mut members: Vec<Value> =
                    rec.body["_members"].as_array().cloned().unwrap_or_default();
                if method == "listInstances" {
                    let items: Vec<Value> = members
                        .iter()
                        .map(|m| json!({"instance": m, "status": "RUNNING"}))
                        .collect();
                    return Some(Ok(
                        json!({"kind": "compute#instanceGroupsListInstances", "items": items}),
                    ));
                }
                let named: Vec<Value> = body["instances"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|i| i["instance"].as_str())
                    .map(|i| json!(full_url(project, &loc, "instances", i)))
                    .collect();
                let added = method == "addInstances";
                if added {
                    for i in &named {
                        let url = i.as_str().unwrap_or_default();
                        if !self.exists(ctx, url.trim_start_matches(BASE)) {
                            return Some(Err(invalid_field("instance", "No such instance.")));
                        }
                    }
                    members.extend(named);
                } else if method == "removeInstances" {
                    members.retain(|m| !named.contains(m));
                }
                let ports = body["namedPorts"].clone();
                let id = rec.body["id"].as_str().unwrap_or_default().to_string();
                if let Err(e) = self.mutate(ctx, rec, |b| {
                    if method == "setNamedPorts" {
                        b["namedPorts"] = ports;
                    } else {
                        b["size"] = json!(members.len());
                        b["_members"] = json!(members);
                    }
                }) {
                    return Some(Err(e));
                }
                self.operation(ctx, project, &loc, method, key, &id)
            }
            "setTarget" | "setUrlMap" | "setSslCertificates" | "setInstanceTemplate" => {
                let rec = match self.get(ctx, coll, key) {
                    Ok(r) => r,
                    Err(e) => return Some(Err(e)),
                };
                let mut change = body.as_object().cloned().unwrap_or_default();
                if let Err(e) = self.resolve_references(ctx, project, &loc, &mut change) {
                    return Some(Err(e));
                }
                let id = rec.body["id"].as_str().unwrap_or_default().to_string();
                if let Err(e) = self.mutate(ctx, rec, |b| {
                    for (k, v) in change {
                        b[k] = v;
                    }
                }) {
                    return Some(Err(e));
                }
                self.operation(ctx, project, &loc, method, key, &id)
            }
            "listManagedInstances" | "listErrors" | "listPerInstanceConfigs" => {
                // Managed groups create no instances, so there is nothing to report.
                let field = if method == "listManagedInstances" {
                    "managedInstances"
                } else {
                    "items"
                };
                self.get(ctx, coll, key).map(|_| json!({ field: [] }))
            }
            "getHealth" => self.health(ctx, coll, project, &loc, key, body),
            "invalidateCache" => match self.get(ctx, coll, key) {
                Ok(rec) => self.operation(
                    ctx,
                    project,
                    &loc,
                    method,
                    key,
                    rec.body["id"].as_str().unwrap_or_default(),
                ),
                Err(e) => Err(e),
            },
            _ => return None,
        })
    }
}
