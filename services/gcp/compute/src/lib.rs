#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::iam;
use mcle_cloud_gcp::{digits, ts};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

mod more;

const BASE: &str = "https://www.googleapis.com/compute/v1/";
const OPERATION: &str = "compute_operation";

#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Global,
    Region,
    Zone,
}

/// A collection: its API resource name, scope, path parameter and URL segment.
struct Coll {
    api: &'static str,
    scope: Scope,
    param: &'static str,
    segment: &'static str,
    kind: &'static str,
}

const COLLS: &[Coll] = &[
    Coll {
        api: "networks",
        scope: Scope::Global,
        param: "network",
        segment: "networks",
        kind: "network",
    },
    Coll {
        api: "subnetworks",
        scope: Scope::Region,
        param: "subnetwork",
        segment: "subnetworks",
        kind: "subnetwork",
    },
    Coll {
        api: "firewalls",
        scope: Scope::Global,
        param: "firewall",
        segment: "firewalls",
        kind: "firewall",
    },
    Coll {
        api: "addresses",
        scope: Scope::Region,
        param: "address",
        segment: "addresses",
        kind: "address",
    },
    Coll {
        api: "globalAddresses",
        scope: Scope::Global,
        param: "address",
        segment: "addresses",
        kind: "address",
    },
    Coll {
        api: "routers",
        scope: Scope::Region,
        param: "router",
        segment: "routers",
        kind: "router",
    },
    Coll {
        api: "disks",
        scope: Scope::Zone,
        param: "disk",
        segment: "disks",
        kind: "disk",
    },
    Coll {
        api: "instances",
        scope: Scope::Zone,
        param: "instance",
        segment: "instances",
        kind: "instance",
    },
    Coll {
        api: "instanceGroupManagers",
        scope: Scope::Zone,
        param: "instanceGroupManager",
        segment: "instanceGroupManagers",
        kind: "instanceGroupManager",
    },
    Coll {
        api: "instanceTemplates",
        scope: Scope::Global,
        param: "instanceTemplate",
        segment: "instanceTemplates",
        kind: "instanceTemplate",
    },
    Coll {
        api: "regionInstanceGroupManagers",
        scope: Scope::Region,
        param: "instanceGroupManager",
        segment: "instanceGroupManagers",
        kind: "instanceGroupManager",
    },
];

/// Fields the service owns; inserts and updates never take them from the client.
const OWNED: [&str; 7] = [
    "id",
    "kind",
    "selfLink",
    "creationTimestamp",
    "region",
    "zone",
    "status",
];

/// Compute Engine resources as Compute stores them: every mutation answers with a finished
/// operation, references are kept as full URLs.
pub struct Compute {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(Compute {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

fn valid_resource_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=63).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[b.len() - 1] != b'-'
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn parse_cidr(cidr: &str) -> Option<(std::net::Ipv4Addr, u32)> {
    let (ip, bits) = cidr.split_once('/')?;
    let bits = bits.parse::<u32>().ok().filter(|b| *b <= 32)?;
    Some((ip.parse().ok()?, bits))
}

fn error(kind: ErrorKind, reason: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(reason)
}

/// `projects/p/global/networks/n` from a full URL, a partial path or a bare name.
fn full_url(project: &str, scope: &str, segment: &str, value: &str) -> String {
    if value.starts_with("https://") {
        return value.to_string();
    }
    if let Some(i) = value.find("projects/") {
        return format!("{BASE}{}", &value[i..]);
    }
    if value.contains('/') {
        return format!("{BASE}projects/{project}/{value}");
    }
    format!("{BASE}projects/{project}/{scope}/{segment}/{value}")
}

fn set(body: &mut Map<String, Value>, k: &str, v: Value) {
    body.entry(k).or_insert(v);
}

/// A record without the fields MCLE keeps for itself.
fn public(mut body: Value) -> Value {
    if let Some(o) = body.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    body
}

fn last(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or(url)
}

fn location(input: &OpInput, scope: Scope) -> String {
    match scope {
        Scope::Global => "global".into(),
        Scope::Region => format!("regions/{}", input.param("region").unwrap_or_default()),
        Scope::Zone => format!("zones/{}", input.param("zone").unwrap_or_default()),
    }
}

fn valid_region(r: &str) -> bool {
    let Some((area, rest)) = r.split_once('-') else {
        return false;
    };
    let letters = rest.trim_end_matches(|c: char| c.is_ascii_digit());
    !area.is_empty()
        && area.bytes().all(|c| c.is_ascii_lowercase())
        && !letters.is_empty()
        && letters.len() < rest.len()
        && letters.bytes().all(|c| c.is_ascii_lowercase())
}

fn valid_zone(z: &str) -> bool {
    z.rsplit_once('-').is_some_and(|(r, s)| {
        valid_region(r) && s.len() == 1 && s.bytes().all(|c| c.is_ascii_lowercase())
    })
}

fn stale_fingerprint(what: &str) -> CloudError {
    error(
        ErrorKind::InvalidArgument,
        "conditionNotMet",
        format!("Supplied fingerprint does not match current {what} fingerprint."),
    )
    .with_status(412)
}

fn invalid_field(field: &str, msg: &str) -> CloudError {
    error(
        ErrorKind::InvalidArgument,
        "invalid",
        format!("Invalid value for field '{field}': {msg}"),
    )
}

fn region_of_zone(zone: &str) -> &str {
    zone.rsplit_once('-').map_or(zone, |(r, _)| r)
}

impl Compute {
    fn now(&self) -> String {
        ts(self.host.clock.now())
    }

    fn fingerprint(&self) -> String {
        self.host.ids.hex(8)
    }

    fn operation(
        &self,
        ctx: &RequestContext,
        project: &str,
        loc: &str,
        kind: &str,
        target: &str,
        target_id: &str,
    ) -> Result<Value, CloudError> {
        let name = format!(
            "operation-{}-{}",
            self.host.clock.now().unix_timestamp(),
            self.host.ids.hex(12)
        );
        let key = format!("projects/{project}/{loc}/operations/{name}");
        let now = self.now();
        let mut op = json!({
            "kind": "compute#operation",
            "id": digits(&self.host, 19),
            "name": name,
            "operationType": kind,
            "targetLink": format!("{BASE}{target}"),
            "targetId": target_id,
            "status": "DONE",
            "user": "mcle@mcle-project.iam.gserviceaccount.com",
            "progress": 100,
            "insertTime": now,
            "startTime": now,
            "endTime": now,
            "selfLink": format!("{BASE}{key}"),
        });
        if let Some(z) = loc.strip_prefix("zones/") {
            op["zone"] = json!(format!("{BASE}projects/{project}/zones/{z}"));
        } else if let Some(r) = loc.strip_prefix("regions/") {
            op["region"] = json!(format!("{BASE}projects/{project}/regions/{r}"));
        }
        let t = CrudTarget {
            id: key,
            name,
            parent: format!("projects/{project}/{loc}/operations/"),
        };
        self.engine
            .create(&ctx.sandbox, OPERATION, &t, op.clone())?;
        Ok(op)
    }

    fn get(&self, ctx: &RequestContext, coll: &Coll, key: &str) -> Result<CrudRecord, CloudError> {
        let by_id = || {
            let (prefix, id) = key.rsplit_once('/')?;
            if !id.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            self.engine
                .list_all_with_id_prefix(&ctx.sandbox, &format!("{prefix}/"))
                .into_iter()
                .find(|r| r.body["id"] == id)
        };
        self.engine
            .get(&ctx.sandbox, coll.kind, key)
            .or_else(by_id)
            .ok_or_else(|| {
                error(
                    ErrorKind::NotFound,
                    "notFound",
                    format!("The resource '{key}' was not found"),
                )
            })
    }

    fn defaults(
        &self,
        ctx: &RequestContext,
        coll: &Coll,
        project: &str,
        loc: &str,
        body: &mut Map<String, Value>,
    ) -> Result<(), CloudError> {
        let region = loc.strip_prefix("regions/").unwrap_or_default().to_string();
        let zone = loc.strip_prefix("zones/").unwrap_or_default().to_string();
        let mut url_field = |field: &str, scope: &str, segment: &str| {
            if let Some(v) = body.get(field).and_then(Value::as_str) {
                let u = full_url(project, scope, segment, v);
                body.insert(field.into(), json!(u));
            }
        };
        url_field("network", "global", "networks");
        url_field("subnetwork", &format!("regions/{region}"), "subnetworks");
        match coll.kind {
            "network" => {
                set(body, "autoCreateSubnetworks", json!(true));
                set(body, "routingConfig", json!({"routingMode": "REGIONAL"}));
                set(body, "mtu", json!(1460));
                set(
                    body,
                    "networkFirewallPolicyEnforcementOrder",
                    json!("AFTER_CLASSIC_FIREWALL"),
                );
            }
            "subnetwork" => {
                let cidr = body
                    .get("ipCidrRange")
                    .and_then(Value::as_str)
                    .unwrap_or("10.0.0.0/24");
                let gw = cidr.split('/').next().unwrap_or_default();
                let gw = match gw.rsplit_once('.') {
                    Some((a, _)) => format!("{a}.1"),
                    None => gw.to_string(),
                };
                set(body, "gatewayAddress", json!(gw));
                set(body, "privateIpGoogleAccess", json!(false));
                set(body, "purpose", json!("PRIVATE"));
                set(body, "stackType", json!("IPV4_ONLY"));
                set(body, "fingerprint", json!(self.fingerprint()));
            }
            "firewall" => {
                set(body, "direction", json!("INGRESS"));
                set(body, "priority", json!(1000));
                set(body, "disabled", json!(false));
                set(body, "logConfig", json!({"enable": false}));
                set(
                    body,
                    "network",
                    json!(format!("{BASE}projects/{project}/global/networks/default")),
                );
            }
            "address" => {
                let internal = body.get("addressType").and_then(Value::as_str) == Some("INTERNAL")
                    || body.get("purpose").and_then(Value::as_str) == Some("VPC_PEERING");
                set(
                    body,
                    "addressType",
                    json!(if internal { "INTERNAL" } else { "EXTERNAL" }),
                );
                let n = self.host.ids.pick_alphabet(2, b"123456789");
                let ip = if body.get("purpose").and_then(Value::as_str) == Some("VPC_PEERING") {
                    format!("10.{}.0.0", 100 + n.parse::<u32>().unwrap_or(1) % 150)
                } else if internal {
                    format!("10.128.0.{}", 10 + n.parse::<u32>().unwrap_or(1) % 200)
                } else {
                    format!("34.{}.{}.{}", 60 + n.parse::<u32>().unwrap_or(1) % 60, n, 7)
                };
                set(body, "address", json!(ip));
                set(body, "status", json!("RESERVED"));
                if !internal {
                    set(body, "networkTier", json!("PREMIUM"));
                }
                set(body, "ipVersion", json!("IPV4"));
                set(body, "labelFingerprint", json!(self.fingerprint()));
            }
            "router" => {
                set(body, "encryptedInterconnectRouter", json!(false));
            }
            "disk" => {
                let ty = body
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("pd-standard")
                    .to_string();
                body.insert(
                    "type".into(),
                    json!(full_url(
                        project,
                        &format!("zones/{zone}"),
                        "diskTypes",
                        &ty
                    )),
                );
                if let Some(img) = body.get("sourceImage").and_then(Value::as_str) {
                    let u = full_url(project, "global", "images", img);
                    body.insert("sourceImage".into(), json!(u));
                    body.insert("sourceImageId".into(), json!(digits(&self.host, 19)));
                }
                body.entry("sizeGb").or_insert(json!("10"));
                if let Some(n) = body.get("sizeGb").and_then(Value::as_u64) {
                    body.insert("sizeGb".into(), json!(n.to_string()));
                }
                body.entry("status").or_insert(json!("READY"));
                body.entry("physicalBlockSizeBytes")
                    .or_insert(json!("4096"));
                body.entry("labelFingerprint")
                    .or_insert(json!(self.fingerprint()));
            }
            "instance" => self.instance_defaults(ctx, project, &zone, body)?,
            "instanceGroupManager" => {
                let tpl_url = |t: &str| full_url(project, "global", "instanceTemplates", t);
                let versioned: Vec<String> = body
                    .get("versions")
                    .and_then(Value::as_array)
                    .map(|v| {
                        v.iter()
                            .filter_map(|e| e["instanceTemplate"].as_str().map(tpl_url))
                            .collect()
                    })
                    .unwrap_or_default();
                let top = body
                    .get("instanceTemplate")
                    .and_then(Value::as_str)
                    .map(tpl_url);
                if top.is_none() && versioned.is_empty() {
                    return Err(error(
                        ErrorKind::InvalidArgument,
                        "required",
                        "Required field 'resource.instanceTemplate' not specified",
                    ));
                }
                for tpl in top.iter().chain(versioned.iter()) {
                    self.get(ctx, &COLLS[9], tpl.strip_prefix(BASE).unwrap_or(tpl))?;
                }
                if let Some(tpl) = top {
                    body.insert("instanceTemplate".into(), json!(tpl));
                }
                if let Some(vs) = body.get_mut("versions").and_then(Value::as_array_mut) {
                    for e in vs {
                        if let Some(t) = e["instanceTemplate"].as_str().map(tpl_url) {
                            e["instanceTemplate"] = json!(t);
                        }
                    }
                }
                let name = body
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                set(body, "targetSize", json!(0));
                set(body, "baseInstanceName", json!(name));
                set(
                    body,
                    "instanceGroup",
                    json!(format!(
                        "{BASE}projects/{project}/zones/{zone}/instanceGroups/{name}"
                    )),
                );
                set(body, "status", json!({"isStable": true}));
            }
            _ => {}
        }
        Ok(())
    }

    fn instance_defaults(
        &self,
        ctx: &RequestContext,
        project: &str,
        zone: &str,
        body: &mut Map<String, Value>,
    ) -> Result<(), CloudError> {
        if !valid_zone(zone) {
            return Err(error(
                ErrorKind::NotFound,
                "notFound",
                format!("The resource 'projects/{project}/zones/{zone}' was not found"),
            ));
        }
        let region = region_of_zone(zone).to_string();
        if let Some(mt) = body.get("machineType").and_then(Value::as_str) {
            let u = full_url(project, &format!("zones/{zone}"), "machineTypes", mt);
            body.insert("machineType".into(), json!(u));
        }
        let name = body
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut nics = body
            .get("networkInterfaces")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for (i, nic) in nics.iter_mut().enumerate() {
            let network = nic["network"].as_str().unwrap_or("default").to_string();
            nic["network"] = json!(full_url(project, "global", "networks", &network));
            if let Some(sub) = nic["subnetwork"].as_str().map(str::to_string) {
                nic["subnetwork"] = json!(full_url(
                    project,
                    &format!("regions/{region}"),
                    "subnetworks",
                    &sub
                ));
            }
            nic["name"] = json!(format!("nic{i}"));
            if nic["networkIP"].is_null() {
                nic["networkIP"] = json!(format!("10.128.0.{}", 2 + i));
            }
            nic["stackType"] = json!("IPV4_ONLY");
            nic["fingerprint"] = json!(self.fingerprint());
            nic["kind"] = json!("compute#networkInterface");
            for ac in nic["accessConfigs"].as_array_mut().into_iter().flatten() {
                ac["kind"] = json!("compute#accessConfig");
                ac["type"] = json!("ONE_TO_ONE_NAT");
                if ac["name"].is_null() {
                    ac["name"] = json!("external-nat");
                }
                if ac["natIP"].is_null() {
                    ac["natIP"] = json!(format!("35.{}.10.{}", 200 + i, 20 + i));
                }
                if ac["networkTier"].is_null() {
                    ac["networkTier"] = json!("PREMIUM");
                }
            }
        }
        body.insert("networkInterfaces".into(), json!(nics));
        let mut disks = body
            .get("disks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let disk_names: Vec<String> = disks
            .iter()
            .enumerate()
            .map(|(i, d)| {
                d["initializeParams"]["diskName"].as_str().map_or_else(
                    || {
                        if i == 0 {
                            return name.clone();
                        }
                        let sfx = |tag: &str| {
                            let suffix = format!("-{tag}{i}");
                            let keep = 63 - suffix.len();
                            format!("{}{suffix}", &name[..name.len().min(keep)])
                        };
                        let first = sfx("");
                        if first == name {
                            sfx("d")
                        } else {
                            first
                        }
                    },
                    str::to_string,
                )
            })
            .collect();
        for (d, n) in disks.iter().zip(&disk_names) {
            if d["source"].is_null() && !valid_resource_name(n) {
                return Err(invalid_field(
                    "disks.initializeParams.diskName",
                    &format!("'{n}' is not a valid disk name."),
                ));
            }
        }
        for (i, d) in disks.iter_mut().enumerate() {
            let boot = d["boot"].as_bool().unwrap_or(i == 0);
            let disk_name = disk_names[i].clone();
            if d["source"].is_null() {
                let p = &d["initializeParams"];
                let mut disk = Map::new();
                disk.insert("name".into(), json!(disk_name));
                for (src, dst) in [
                    ("diskSizeGb", "sizeGb"),
                    ("diskType", "type"),
                    ("sourceImage", "sourceImage"),
                    ("labels", "labels"),
                ] {
                    if !p[src].is_null() {
                        disk.insert(dst.into(), p[src].clone());
                    }
                }
                if disk.get("sourceImage").is_none() {
                    disk.insert(
                        "sourceImage".into(),
                        json!("projects/debian-cloud/global/images/family/debian-12"),
                    );
                }
                let coll = &COLLS[6];
                let disk = self.insert(ctx, coll, project, &format!("zones/{zone}"), disk)?;
                d["source"] = disk["selfLink"].clone();
                d["diskSizeGb"] = disk["sizeGb"].clone();
            } else {
                let src = d["source"].as_str().unwrap_or_default().to_string();
                d["source"] = json!(full_url(project, &format!("zones/{zone}"), "disks", &src));
            }
            if let Some(o) = d.as_object_mut() {
                o.remove("initializeParams");
                o.entry("deviceName").or_insert(json!(if boot {
                    "persistent-disk-0".to_string()
                } else {
                    format!("persistent-disk-{i}")
                }));
                o.entry("autoDelete").or_insert(json!(boot));
            }
            d["boot"] = json!(boot);
            d["index"] = json!(i);
            d["kind"] = json!("compute#attachedDisk");
            d["type"] = json!("PERSISTENT");
            d["mode"] = json!(d["mode"].as_str().unwrap_or("READ_WRITE"));
            d["interface"] = json!(d["interface"].as_str().unwrap_or("SCSI"));
        }
        body.insert("disks".into(), json!(disks));
        let mut meta = body.get("metadata").cloned().unwrap_or_else(|| json!({}));
        meta["kind"] = json!("compute#metadata");
        meta["fingerprint"] = json!(self.fingerprint());
        body.insert("metadata".into(), meta);
        let mut tags = body.get("tags").cloned().unwrap_or_else(|| json!({}));
        tags["fingerprint"] = json!(self.fingerprint());
        body.insert("tags".into(), tags);
        let mut sched = body.get("scheduling").cloned().unwrap_or_else(|| json!({}));
        for (k, v) in [
            ("onHostMaintenance", json!("MIGRATE")),
            ("automaticRestart", json!(true)),
            ("preemptible", json!(false)),
            ("provisioningModel", json!("STANDARD")),
        ] {
            if sched[k].is_null() {
                sched[k] = v;
            }
        }
        body.insert("scheduling".into(), sched);
        for (k, v) in [
            ("status", json!("RUNNING")),
            ("cpuPlatform", json!("Intel Broadwell")),
            ("labelFingerprint", json!(self.fingerprint())),
            ("fingerprint", json!(self.fingerprint())),
            ("startRestricted", json!(false)),
            ("deletionProtection", json!(false)),
            ("canIpForward", json!(false)),
            ("lastStartTimestamp", json!(self.now())),
        ] {
            body.entry(k).or_insert(v);
        }
        Ok(())
    }

    fn insert(
        &self,
        ctx: &RequestContext,
        coll: &Coll,
        project: &str,
        loc: &str,
        mut body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let name = body
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                error(
                    ErrorKind::InvalidArgument,
                    "required",
                    "Required field 'resource.name' not specified",
                )
            })?
            .to_string();
        if !valid_resource_name(&name) {
            return Err(error(
                ErrorKind::InvalidArgument,
                "invalid",
                format!("Invalid value for field 'resource.name': '{name}'. Must be a match of regex '[a-z]([-a-z0-9]{{0,61}}[a-z0-9])?'"),
            ));
        }
        self.validate_network_insert(ctx, coll, project, &body)?;
        let key = format!("projects/{project}/{loc}/{}/{name}", coll.segment);
        if self.engine.get(&ctx.sandbox, coll.kind, &key).is_some() {
            return Err(error(
                ErrorKind::Conflict,
                "alreadyExists",
                format!("The resource '{key}' already exists"),
            ));
        }
        for k in OWNED {
            body.remove(k);
        }
        self.defaults(ctx, coll, project, loc, &mut body)?;
        if more::COLLS.iter().any(|c| c.api == coll.api) {
            self.more_defaults(ctx, coll, project, loc, &mut body)?;
            self.resolve_references(ctx, project, loc, &mut body)?;
        }
        let id = digits(&self.host, 19);
        body.insert("kind".into(), json!(format!("compute#{}", coll.kind)));
        body.insert("id".into(), json!(id));
        body.insert("creationTimestamp".into(), json!(self.now()));
        body.insert("selfLink".into(), json!(format!("{BASE}{key}")));
        body.insert(
            "selfLinkWithId".into(),
            json!(format!(
                "{BASE}projects/{project}/{loc}/{}/{id}",
                coll.segment
            )),
        );
        if let Some(r) = loc.strip_prefix("regions/") {
            body.insert(
                "region".into(),
                json!(format!("{BASE}projects/{project}/regions/{r}")),
            );
        }
        if let Some(z) = loc.strip_prefix("zones/") {
            body.insert(
                "zone".into(),
                json!(format!("{BASE}projects/{project}/zones/{z}")),
            );
        }
        if !matches!(
            coll.kind,
            "instance" | "disk" | "address" | "snapshot" | "image" | "autoscaler"
        ) {
            body.entry("status").or_insert(Value::Null);
            if body.get("status") == Some(&Value::Null) {
                body.remove("status");
            }
        }
        let t = CrudTarget {
            id: key.clone(),
            name,
            parent: format!("projects/{project}/{loc}/{}/", coll.segment),
        };
        let rec = self
            .engine
            .create(&ctx.sandbox, coll.kind, &t, Value::Object(body))?
            .ok_or_else(|| {
                error(
                    ErrorKind::Conflict,
                    "alreadyExists",
                    format!("The resource '{key}' already exists"),
                )
            })?;
        if coll.kind == "subnetwork" {
            self.link_subnetwork(ctx, &rec.body, true)?;
        }
        Ok(rec.body)
    }

    fn validate_network_insert(
        &self,
        ctx: &RequestContext,
        coll: &Coll,
        project: &str,
        body: &Map<String, Value>,
    ) -> Result<(), CloudError> {
        let required = |field: &str| {
            body.get(field)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| {
                    error(
                        ErrorKind::InvalidArgument,
                        "required",
                        format!("Required field 'resource.{field}' not specified"),
                    )
                })
        };
        let network_must_exist = |net: &str| {
            let key = format!("projects/{project}/global/networks/{}", last(net));
            if last(net) == "default" || self.engine.get(&ctx.sandbox, "network", &key).is_some() {
                return Ok(());
            }
            Err(error(
                ErrorKind::NotFound,
                "notFound",
                format!("The resource '{key}' was not found"),
            ))
        };
        match coll.kind {
            "subnetwork" => {
                let net = required("network")?;
                let cidr = required("ipCidrRange")?;
                if parse_cidr(cidr).is_none_or(|(_, bits)| !(4..=29).contains(&bits)) {
                    return Err(error(
                        ErrorKind::InvalidArgument,
                        "invalid",
                        format!("Invalid IPCidrRange: {cidr}"),
                    ));
                }
                network_must_exist(net)?;
            }
            "router" => {
                network_must_exist(required("network")?)?;
            }
            "firewall" => {
                if let Some(p) = body.get("priority").and_then(Value::as_i64) {
                    if !(0..=65535).contains(&p) {
                        return Err(error(
                            ErrorKind::InvalidArgument,
                            "invalid",
                            "Invalid value for field 'resource.priority': must be between 0 and 65535",
                        ));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Keeps a network's `subnetworks` list in step with its subnetworks.
    fn link_subnetwork(
        &self,
        ctx: &RequestContext,
        sub: &Value,
        add: bool,
    ) -> Result<(), CloudError> {
        let Some(net) = sub["network"].as_str().and_then(|n| n.strip_prefix(BASE)) else {
            return Ok(());
        };
        if let Some(rec) = self.engine.get(&ctx.sandbox, "network", net) {
            let mut body = rec.body.clone();
            let mut list: Vec<Value> = body["subnetworks"].as_array().cloned().unwrap_or_default();
            list.retain(|s| *s != sub["selfLink"]);
            if add {
                list.push(sub["selfLink"].clone());
            }
            body["subnetworks"] = json!(list);
            self.engine.replace(&ctx.sandbox, rec, body)?;
        }
        Ok(())
    }

    fn mutate(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        f: impl FnOnce(&mut Value),
    ) -> Result<Value, CloudError> {
        let mut body = rec.body.clone();
        f(&mut body);
        Ok(self.engine.replace(&ctx.sandbox, rec, body)?.body)
    }

    fn collection(
        &self,
        ctx: &RequestContext,
        coll: &Coll,
        method: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let project = input.param("project").unwrap_or_default().to_string();
        let loc = location(input, coll.scope);
        if method == "aggregatedList" {
            return self.aggregated(ctx, coll, &project, input);
        }
        if method.ends_with("IamPolicy") || method == "testIamPermissions" {
            let name = input.param("resource").unwrap_or_default();
            let key = format!("projects/{project}/{loc}/{}/{name}", coll.segment);
            let key = self.get(ctx, coll, &key)?.id;
            let op = format!("{}.{method}", coll.api);
            return match iam::serve_policy_op(&self.host, ctx, &op, &key, input) {
                Some(out) => match out?.body {
                    mcle_sdk::io::Body::Json(v) => Ok(v),
                    _ => Ok(json!({})),
                },
                None => Err(CloudError::not_implemented("compute", &op)),
            };
        }
        if method == "insert" {
            let body = input.body.as_object().cloned().unwrap_or_default();
            let created = self.insert(ctx, coll, &project, &loc, body)?;
            let target = created["selfLink"]
                .as_str()
                .unwrap_or_default()
                .trim_start_matches(BASE)
                .to_string();
            return self.operation(
                ctx,
                &project,
                &loc,
                "insert",
                &target,
                created["id"].as_str().unwrap_or_default(),
            );
        }
        if method == "list" {
            let prefix = format!("projects/{project}/{loc}/{}/", coll.segment);
            let items: Vec<Value> = self
                .engine
                .list(sb, coll.kind, &prefix)
                .into_iter()
                .filter(|r| r.parent == prefix)
                .map(|r| public(r.body))
                .collect();
            return Ok(
                json!({"kind": format!("compute#{}List", coll.kind), "id": prefix, "items": items, "selfLink": format!("{BASE}{}", prefix.trim_end_matches('/'))}),
            );
        }
        // `autoscalers.patch` and `update` name the resource in the query or the body.
        let name = input
            .param(coll.param)
            .or_else(|| input.param("resource"))
            .or_else(|| input.query(coll.param))
            .or_else(|| input.body["name"].as_str())
            .unwrap_or_default();
        let key = format!("projects/{project}/{loc}/{}/{name}", coll.segment);
        if let Some(out) = self.more_methods(ctx, coll, method, input, &key) {
            return out;
        }
        let rec = self.get(ctx, coll, &key)?;
        let key = rec.id.clone();
        let id = rec.body["id"].as_str().unwrap_or_default().to_string();
        let body = &input.body;
        let op_kind = match method {
            "get" => return Ok(public(rec.body)),
            "getRouterStatus" => {
                return Ok(
                    json!({"kind": "compute#routerStatusResponse", "result": {"network": rec.body["network"], "natStatus": rec.body["nats"].as_array().into_iter().flatten().map(|n| json!({"name": n["name"]})).collect::<Vec<_>>()}}),
                );
            }
            "delete" => {
                if coll.kind == "instance" {
                    if rec.body["deletionProtection"] == true {
                        return Err(error(ErrorKind::InvalidArgument, "resourceIsProtected", format!("Resource cannot be deleted if it's protected against deletion: {key}")));
                    }
                    for d in rec.body["disks"].as_array().into_iter().flatten() {
                        if d["autoDelete"] == true {
                            if let Some(src) =
                                d["source"].as_str().and_then(|s| s.strip_prefix(BASE))
                            {
                                self.engine.delete(sb, "disk", src);
                            }
                        }
                    }
                }
                if coll.kind == "network"
                    && rec.body["subnetworks"]
                        .as_array()
                        .is_some_and(|s| !s.is_empty())
                {
                    return Err(error(
                        ErrorKind::InvalidArgument,
                        "resourceInUseByAnotherResource",
                        format!(
                            "The network resource '{key}' is already being used by '{}'",
                            rec.body["subnetworks"][0]
                        ),
                    ));
                }
                if coll.kind == "instanceTemplate" {
                    let prefix = format!("projects/{project}/");
                    if let Some(g) = self
                        .engine
                        .list(sb, "instanceGroupManager", &prefix)
                        .into_iter()
                        .find(|g| {
                            g.body["instanceTemplate"] == rec.body["selfLink"]
                                || g.body["versions"].as_array().is_some_and(|v| {
                                    v.iter()
                                        .any(|e| e["instanceTemplate"] == rec.body["selfLink"])
                                })
                        })
                    {
                        return Err(error(
                            ErrorKind::InvalidArgument,
                            "resourceInUseByAnotherResource",
                            format!(
                                "The instance_template resource '{key}' is already being used by '{}'",
                                g.body["selfLink"].as_str().unwrap_or_default()
                            ),
                        ));
                    }
                }
                if coll.kind == "subnetwork" {
                    self.link_subnetwork(ctx, &rec.body, false)?;
                }
                if more::COLLS.iter().any(|c| c.api == coll.api) || coll.kind == "instanceGroup" {
                    let link = rec.body["selfLink"].as_str().unwrap_or_default();
                    if let Some(user) = self.user_of(ctx, &project, link) {
                        return Err(error(
                            ErrorKind::InvalidArgument,
                            "resourceInUseByAnotherResource",
                            format!(
                                "The {} resource '{key}' is already being used by '{user}'",
                                coll.kind
                            ),
                        ));
                    }
                }
                self.engine.delete(sb, coll.kind, &key);
                "delete"
            }
            "patch" | "update" => {
                let replace = method == "update";
                let mut change = body.as_object().cloned().unwrap_or_default();
                if more::COLLS.iter().any(|c| c.api == coll.api) {
                    self.resolve_references(ctx, &project, &loc, &mut change)?;
                }
                self.mutate(ctx, rec, |b| {
                    let Some(o) = b.as_object_mut() else {
                        return;
                    };
                    if replace && matches!(coll.kind, "firewall" | "router") {
                        o.retain(|k, _| {
                            OWNED.contains(&k.as_str()) || k == "name" || k == "selfLinkWithId"
                        });
                    }
                    {
                        for (k, v) in &change {
                            if OWNED.contains(&k.as_str()) || k == "name" || k == "selfLinkWithId" {
                                continue;
                            }
                            if v.is_null() && !replace {
                                o.remove(k);
                            } else {
                                o.insert(k.clone(), v.clone());
                            }
                        }
                    }
                    if coll.kind == "firewall" {
                        o.entry("direction").or_insert(json!("INGRESS"));
                        o.entry("priority").or_insert(json!(1000));
                    }
                    for f in ["network", "subnetwork"] {
                        if let Some(v) = o.get(f).and_then(Value::as_str) {
                            let u = full_url(&project, "global", "networks", v);
                            o.insert(f.into(), json!(u));
                        }
                    }
                    o.insert("fingerprint".into(), json!(self.fingerprint()));
                })?;
                method
            }
            "setLabels" => {
                if body["labelFingerprint"]
                    .as_str()
                    .is_some_and(|f| Some(f) != rec.body["labelFingerprint"].as_str())
                {
                    return Err(stale_fingerprint("label"));
                }
                self.mutate(ctx, rec, |b| {
                    b["labels"] = body["labels"].clone();
                    b["labelFingerprint"] = json!(self.fingerprint());
                })?;
                "setLabels"
            }
            "setMetadata" => {
                if body["fingerprint"]
                    .as_str()
                    .is_some_and(|f| Some(f) != rec.body["metadata"]["fingerprint"].as_str())
                {
                    return Err(stale_fingerprint("metadata"));
                }
                self.mutate(ctx, rec, |b| {
                    let mut m = body.clone();
                    m["kind"] = json!("compute#metadata");
                    m["fingerprint"] = json!(self.fingerprint());
                    b["metadata"] = m;
                })?;
                "setMetadata"
            }
            "setTags" => {
                if body["fingerprint"]
                    .as_str()
                    .is_some_and(|f| Some(f) != rec.body["tags"]["fingerprint"].as_str())
                {
                    return Err(stale_fingerprint("tags"));
                }
                self.mutate(ctx, rec, |b| {
                    let mut t = body.clone();
                    t["fingerprint"] = json!(self.fingerprint());
                    b["tags"] = t;
                })?;
                "setTags"
            }
            "start" | "stop" => {
                let status = if method == "start" {
                    "RUNNING"
                } else {
                    "TERMINATED"
                };
                self.mutate(ctx, rec, |b| b["status"] = json!(status))?;
                method
            }
            "setMachineType" => {
                if rec.body["status"] != "TERMINATED" {
                    return Err(error(
                        ErrorKind::InvalidArgument,
                        "resourceNotReady",
                        format!("Instance '{key}' must be stopped to change its machine type."),
                    ));
                }
                let mt = full_url(
                    &project,
                    &loc,
                    "machineTypes",
                    body["machineType"].as_str().unwrap_or_default(),
                );
                self.mutate(ctx, rec, |b| b["machineType"] = json!(mt))?;
                "setMachineType"
            }
            "setDeletionProtection" => {
                let on = input
                    .query("deletionProtection")
                    .is_none_or(|v| v == "true");
                self.mutate(ctx, rec, |b| b["deletionProtection"] = json!(on))?;
                "setDeletionProtection"
            }
            "attachDisk" | "detachDisk" => {
                let device = input.query("deviceName").unwrap_or_default().to_string();
                let attached = {
                    let mut d = body.clone();
                    if let Some(src) = d["source"].as_str().map(str::to_string) {
                        d["source"] = json!(full_url(&project, &loc, "disks", &src));
                    }
                    if method == "attachDisk" {
                        let src = d["source"].as_str().unwrap_or_default();
                        let key = src.strip_prefix(BASE).unwrap_or(src);
                        self.get(ctx, &COLLS[6], key)?;
                        if rec.body["disks"]
                            .as_array()
                            .is_some_and(|ds| ds.iter().any(|x| x["source"] == d["source"]))
                        {
                            return Err(invalid_field("source", "The disk is already attached."));
                        }
                    } else if !rec.body["disks"]
                        .as_array()
                        .is_some_and(|ds| ds.iter().any(|x| x["deviceName"] == device.as_str()))
                    {
                        return Err(invalid_field(
                            "deviceName",
                            "No disk with this device name is attached.",
                        ));
                    }
                    if d["deviceName"].is_null() {
                        d["deviceName"] = json!(last(d["source"].as_str().unwrap_or_default()));
                    }
                    d["kind"] = json!("compute#attachedDisk");
                    d["type"] = json!("PERSISTENT");
                    d["mode"] = json!(d["mode"].as_str().unwrap_or("READ_WRITE"));
                    d["boot"] = json!(false);
                    d["autoDelete"] = json!(d["autoDelete"].as_bool().unwrap_or(false));
                    d
                };
                self.mutate(ctx, rec, |b| {
                    let disks = b["disks"].as_array_mut();
                    if let Some(disks) = disks {
                        if method == "attachDisk" {
                            let mut d = attached;
                            d["index"] = json!(disks.len());
                            disks.push(d);
                        } else {
                            disks.retain(|d| d["deviceName"] != device.as_str());
                        }
                    }
                })?;
                method
            }
            "resize" if coll.kind == "instanceGroupManager" => {
                let size = input
                    .query("size")
                    .and_then(|s| s.parse::<u64>().ok())
                    .ok_or_else(|| invalid_field("size", "A target size is required."))?;
                self.mutate(ctx, rec, |b| b["targetSize"] = json!(size))?;
                "resize"
            }
            "createSnapshot" => {
                let mut snapshot = body.as_object().cloned().unwrap_or_default();
                snapshot.insert("sourceDisk".into(), rec.body["selfLink"].clone());
                let coll = more::COLLS.iter().find(|c| c.api == "snapshots");
                let coll = coll.ok_or_else(|| CloudError::internal("snapshots"))?;
                self.insert(ctx, coll, &project, "global", snapshot)?;
                "createSnapshot"
            }
            "resize" => {
                let size = body["sizeGb"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| body["sizeGb"].as_u64().map(|n| n.to_string()))
                    .unwrap_or_default();
                let current = rec.body["sizeGb"]
                    .as_str()
                    .and_then(|n| n.parse::<u64>().ok())
                    .unwrap_or(0);
                if size.parse::<u64>().is_ok_and(|n| n <= current) {
                    return Err(invalid_field(
                        "sizeGb",
                        "New disk size must be larger than existing size.",
                    ));
                }
                self.mutate(ctx, rec, |b| b["sizeGb"] = json!(size))?;
                "resize"
            }
            "expandIpCidrRange" => {
                let cidr = body["ipCidrRange"].clone();
                let current = rec.body["ipCidrRange"].as_str().and_then(parse_cidr);
                let wanted = cidr.as_str().and_then(parse_cidr);
                match (current, wanted) {
                    (Some((cip, cbits)), Some((nip, nbits)))
                        if (4..=29).contains(&nbits) && nbits < cbits && u32::from(nip) & (u32::MAX << (32 - nbits)) == u32::from(cip) & (u32::MAX << (32 - nbits)) => {}
                    _ => {
                        return Err(error(
                            ErrorKind::InvalidArgument,
                            "invalid",
                            "Invalid IPCidrRange: the new range must contain and be larger than the current range",
                        ))
                    }
                }
                self.mutate(ctx, rec, |b| b["ipCidrRange"] = cidr)?;
                "expandIpCidrRange"
            }
            "setPrivateIpGoogleAccess" => {
                let on = body["privateIpGoogleAccess"].as_bool().unwrap_or(false);
                self.mutate(ctx, rec, |b| b["privateIpGoogleAccess"] = json!(on))?;
                "setPrivateIpGoogleAccess"
            }
            _ => return Err(CloudError::not_implemented("compute", method)),
        };
        self.operation(ctx, &project, &loc, op_kind, &key, &id)
    }

    fn handle(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let (api, method) = op.split_once('.').unwrap_or((op, ""));
        // Public images are not records: a read of one MCLE does not hold is synthesized.
        let public_image = api == "images"
            && matches!(method, "get" | "getFromFamily")
            && self
                .engine
                .get(
                    &ctx.sandbox,
                    "image",
                    &format!(
                        "projects/{}/global/images/{}",
                        input.param("project").unwrap_or_default(),
                        input.param("image").unwrap_or_default()
                    ),
                )
                .is_none();
        let mut colls = COLLS.iter().chain(more::COLLS);
        if let Some(coll) = colls.find(|c| c.api == api && !public_image) {
            return self.collection(ctx, coll, method, input);
        }
        let project = input.param("project").unwrap_or_default();
        let p = |k| input.param(k).unwrap_or_default();
        Ok(match api {
            "globalOperations" | "regionOperations" | "zoneOperations" => {
                let loc = match api {
                    "globalOperations" => "global".to_string(),
                    "regionOperations" => format!("regions/{}", p("region")),
                    _ => format!("zones/{}", p("zone")),
                };
                let key = format!("projects/{project}/{loc}/operations/{}", p("operation"));
                self.engine
                    .get(&ctx.sandbox, OPERATION, &key)
                    .ok_or_else(|| {
                        error(
                            ErrorKind::NotFound,
                            "notFound",
                            format!("The resource '{key}' was not found"),
                        )
                    })?
                    .body
            }
            "images" => {
                let held = self
                    .engine
                    .list(
                        &ctx.sandbox,
                        "image",
                        &format!("projects/{project}/global/images/"),
                    )
                    .into_iter()
                    .filter(|r| method == "getFromFamily" && r.body["family"] == p("family"))
                    .max_by_key(|r| r.created);
                if let Some(newest) = held {
                    return Ok(newest.body);
                }
                let (name, family) = if method == "getFromFamily" {
                    let f = p("family");
                    (format!("{f}-v20260101"), f.to_string())
                } else {
                    let n = p("image");
                    (
                        n.to_string(),
                        n.rsplit_once("-v").map_or(n, |(f, _)| f).to_string(),
                    )
                };
                json!({
                    "kind": "compute#image",
                    "id": digits(&self.host, 19),
                    "name": name,
                    "family": family,
                    "selfLink": format!("{BASE}projects/{project}/global/images/{name}"),
                    "status": "READY",
                    "diskSizeGb": "10",
                    "archiveSizeBytes": "1000000000",
                    "sourceType": "RAW",
                    "architecture": "X86_64",
                    "creationTimestamp": "2026-01-01T00:00:00.000-00:00",
                })
            }
            "machineTypes" if !valid_zone(p("zone")) => {
                return Err(error(
                    ErrorKind::NotFound,
                    "notFound",
                    format!(
                        "The resource 'projects/{project}/zones/{}' was not found",
                        p("zone")
                    ),
                ))
            }
            "machineTypes" => {
                let mt = p("machineType");
                let parts: Vec<&str> = mt.split('-').collect();
                let num = |i: usize| parts.get(i).and_then(|n| n.parse::<u64>().ok());
                let (cpus, memory_mb) = match parts.as_slice() {
                    ["custom", ..] | [_, "custom", ..] => {
                        let c = parts.len();
                        let (cpus, mem) = (num(c - 2).unwrap_or(2), num(c - 1));
                        (cpus, mem.unwrap_or(cpus * 4096))
                    }
                    _ => {
                        let cpus = parts.last().and_then(|n| n.parse().ok()).unwrap_or(2);
                        (cpus, cpus * 4096)
                    }
                };
                json!({
                    "kind": "compute#machineType",
                    "id": digits(&self.host, 10),
                    "name": mt,
                    "guestCpus": cpus,
                    "memoryMb": memory_mb,
                    "zone": p("zone"),
                    "selfLink": format!("{BASE}projects/{project}/zones/{}/machineTypes/{mt}", p("zone")),
                })
            }
            "zones" if !valid_zone(p("zone")) => {
                return Err(error(
                    ErrorKind::NotFound,
                    "notFound",
                    format!(
                        "The resource 'projects/{project}/zones/{}' was not found",
                        p("zone")
                    ),
                ))
            }
            "regions" if !valid_region(p("region")) => {
                return Err(error(
                    ErrorKind::NotFound,
                    "notFound",
                    format!(
                        "The resource 'projects/{project}/regions/{}' was not found",
                        p("region")
                    ),
                ))
            }
            "zones" => json!({
                "kind": "compute#zone",
                "name": p("zone"),
                "status": "UP",
                "region": format!("{BASE}projects/{project}/regions/{}", region_of_zone(p("zone"))),
                "selfLink": format!("{BASE}projects/{project}/zones/{}", p("zone")),
            }),
            "regions" => json!({
                "kind": "compute#region",
                "name": p("region"),
                "status": "UP",
                "zones": (["a", "b", "c"].iter().map(|z| format!("{BASE}projects/{project}/zones/{}-{z}", p("region"))).collect::<Vec<_>>()),
                "selfLink": format!("{BASE}projects/{project}/regions/{}", p("region")),
            }),
            "projects" => json!({
                "kind": "compute#project",
                "name": project,
                "id": digits(&self.host, 19),
                "defaultServiceAccount": format!("{project}-compute@developer.gserviceaccount.com"),
                "commonInstanceMetadata": {"kind": "compute#metadata", "fingerprint": self.fingerprint()},
                "selfLink": format!("{BASE}projects/{project}"),
            }),
            _ => return Err(CloudError::not_implemented("compute", op)),
        })
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Compute {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A project addressed by its number is the same project.
        for (name, value) in &mut input.path_params {
            if name == "project" {
                *value = iam::project_id(&self.host, &ctx.sandbox, value);
            }
        }
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        mcle_cloud_gcp::refuse_dry_run(&input)?;
        self.handle(ctx, meta.name, &input).map(OpOutput::json)
    }
}
