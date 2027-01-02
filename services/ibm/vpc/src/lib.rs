#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod appliances;
mod compute;
mod extras;
mod groups;
mod lb;
mod members;
mod network;
mod shares;
mod statics;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict, Kind as Store, Records};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// A VPC resource kind: its collection path under `/v1`, the op-name noun, the
/// `resource_type` it reports, the path parameter of its parent (for nested kinds) and its
/// status field with the value it settles at.
pub(crate) struct Kind {
    pub store: Store,
    pub path: &'static str,
    pub noun: &'static str,
    pub plural: &'static str,
    pub rtype: &'static str,
    pub parent: Option<(&'static str, &'static Kind)>,
    pub status: Option<(&'static str, &'static str)>,
    pub crn: bool,
}

macro_rules! kind {
    ($key:literal, $noun:literal, $plural:literal, $path:literal, $rtype:literal, $parent:expr, $status:expr, $crn:literal) => {
        Kind {
            store: Store::new(concat!("vpc.", $key), $noun),
            path: $path,
            noun: $key,
            plural: $plural,
            rtype: $rtype,
            parent: $parent,
            status: $status,
            crn: $crn,
        }
    };
}

pub(crate) static VPC: Kind = kind!(
    "vpc",
    "VPC",
    "vpcs",
    "vpcs",
    "vpc",
    None,
    Some(("status", "available")),
    true
);
pub(crate) static PREFIX: Kind = kind!(
    "vpc_address_prefix",
    "Address prefix",
    "vpc_address_prefixes",
    "address_prefixes",
    "address_prefix",
    Some(("vpc_id", &VPC)),
    None,
    false
);
pub(crate) static TABLE: Kind = kind!(
    "vpc_routing_table",
    "Routing table",
    "vpc_routing_tables",
    "routing_tables",
    "routing_table",
    Some(("vpc_id", &VPC)),
    Some(("lifecycle_state", "stable")),
    true
);
pub(crate) static SUBNET: Kind = kind!(
    "subnet",
    "Subnet",
    "subnets",
    "subnets",
    "subnet",
    None,
    Some(("status", "available")),
    true
);
pub(crate) static SG: Kind = kind!(
    "security_group",
    "Security group",
    "security_groups",
    "security_groups",
    "security_group",
    None,
    None,
    true
);
pub(crate) static SG_RULE: Kind = kind!(
    "security_group_rule",
    "Security group rule",
    "security_group_rules",
    "rules",
    "security_group_rule",
    Some(("security_group_id", &SG)),
    None,
    false
);
pub(crate) static ACL: Kind = kind!(
    "network_acl",
    "Network ACL",
    "network_acls",
    "network_acls",
    "network_acl",
    None,
    None,
    true
);
pub(crate) static ACL_RULE: Kind = kind!(
    "network_acl_rule",
    "Network ACL rule",
    "network_acl_rules",
    "rules",
    "network_acl_rule",
    Some(("network_acl_id", &ACL)),
    None,
    false
);
pub(crate) static PGW: Kind = kind!(
    "public_gateway",
    "Public gateway",
    "public_gateways",
    "public_gateways",
    "public_gateway",
    None,
    Some(("status", "available")),
    true
);
pub(crate) static FIP: Kind = kind!(
    "floating_ip",
    "Floating IP",
    "floating_ips",
    "floating_ips",
    "floating_ip",
    None,
    Some(("status", "available")),
    true
);
pub(crate) static KEY: Kind = kind!("key", "Key", "keys", "keys", "key", None, None, true);
pub(crate) static VOLUME: Kind = kind!(
    "volume",
    "Volume",
    "volumes",
    "volumes",
    "volume",
    None,
    Some(("status", "available")),
    true
);
pub(crate) static INSTANCE: Kind = kind!(
    "instance",
    "Instance",
    "instances",
    "instances",
    "instance",
    None,
    Some(("status", "running")),
    true
);
pub(crate) static LB: Kind = kind!(
    "load_balancer",
    "Load balancer",
    "load_balancers",
    "load_balancers",
    "load_balancer",
    None,
    Some(("provisioning_status", "active")),
    true
);
pub(crate) static POOL: Kind = kind!(
    "load_balancer_pool",
    "Load balancer pool",
    "load_balancer_pools",
    "pools",
    "load_balancer_pool",
    Some(("load_balancer_id", &LB)),
    Some(("provisioning_status", "active")),
    false
);
pub(crate) static LISTENER: Kind = kind!(
    "load_balancer_listener",
    "Load balancer listener",
    "load_balancer_listeners",
    "listeners",
    "load_balancer_listener",
    Some(("load_balancer_id", &LB)),
    Some(("provisioning_status", "active")),
    false
);

pub(crate) static RESERVED_IP: Kind = kind!(
    "subnet_reserved_ip",
    "Reserved IP",
    "subnet_reserved_ips",
    "reserved_ips",
    "subnet_reserved_ip",
    Some(("subnet_id", &SUBNET)),
    Some(("lifecycle_state", "stable")),
    false
);
pub(crate) static MEMBER: Kind = kind!(
    "load_balancer_pool_member",
    "Load balancer pool member",
    "load_balancer_pool_members",
    "members",
    "load_balancer_pool_member",
    Some(("pool_id", &POOL)),
    Some(("provisioning_status", "active")),
    false
);

pub(crate) static SNAPSHOT: Kind = kind!(
    "snapshot",
    "Snapshot",
    "snapshots",
    "snapshots",
    "snapshot",
    None,
    None,
    true
);
pub(crate) static FLOW_LOG: Kind = kind!(
    "flow_log_collector",
    "Flow log collector",
    "flow_log_collectors",
    "flow_log_collectors",
    "flow_log_collector",
    None,
    None,
    true
);
pub(crate) static TEMPLATE: Kind = kind!(
    "instance_template",
    "Instance template",
    "instance_templates",
    "instance/templates",
    "instance_template",
    None,
    None,
    true
);

pub(crate) static IG: Kind = kind!(
    "instance_group",
    "Instance group",
    "instance_groups",
    "instance_groups",
    "instance_group",
    None,
    Some(("status", "healthy")),
    true
);
pub(crate) static IG_MANAGER: Kind = kind!(
    "instance_group_manager",
    "Instance group manager",
    "instance_group_managers",
    "managers",
    "instance_group_manager",
    Some(("instance_group_id", &IG)),
    None,
    false
);
pub(crate) static IG_POLICY: Kind = kind!(
    "instance_group_manager_policy",
    "Instance group manager policy",
    "instance_group_manager_policies",
    "policies",
    "instance_group_manager_policy",
    Some(("instance_group_manager_id", &IG_MANAGER)),
    None,
    false
);
pub(crate) static IG_ACTION: Kind = kind!(
    "instance_group_manager_action",
    "Instance group manager action",
    "instance_group_manager_actions",
    "actions",
    "instance_group_manager_action",
    Some(("instance_group_manager_id", &IG_MANAGER)),
    None,
    false
);
pub(crate) static IG_MEMBERSHIP: Kind = kind!(
    "instance_group_membership",
    "Instance group membership",
    "instance_group_memberships",
    "memberships",
    "instance_group_membership",
    Some(("instance_group_id", &IG)),
    None,
    false
);
pub(crate) static VPN_GATEWAY: Kind = kind!(
    "vpn_gateway",
    "VPN gateway",
    "vpn_gateways",
    "vpn_gateways",
    "vpn_gateway",
    None,
    None,
    true
);
pub(crate) static VPN_CONNECTION: Kind = kind!(
    "vpn_gateway_connection",
    "VPN gateway connection",
    "vpn_gateway_connections",
    "connections",
    "vpn_gateway_connection",
    Some(("vpn_gateway_id", &VPN_GATEWAY)),
    Some(("status", "down")),
    false
);
pub(crate) static IKE: Kind = kind!(
    "ike_policy",
    "IKE policy",
    "ike_policies",
    "ike_policies",
    "ike_policy",
    None,
    None,
    false
);
pub(crate) static IPSEC: Kind = kind!(
    "ipsec_policy",
    "IPsec policy",
    "ipsec_policies",
    "ipsec_policies",
    "ipsec_policy",
    None,
    None,
    false
);
pub(crate) static LB_POLICY: Kind = kind!(
    "load_balancer_listener_policy",
    "Listener policy",
    "load_balancer_listener_policies",
    "policies",
    "load_balancer_listener_policy",
    Some(("listener_id", &LISTENER)),
    Some(("provisioning_status", "active")),
    false
);
pub(crate) static LB_RULE: Kind = kind!(
    "load_balancer_listener_policy_rule",
    "Listener policy rule",
    "load_balancer_listener_policy_rules",
    "rules",
    "load_balancer_listener_policy_rule",
    Some(("policy_id", &LB_POLICY)),
    Some(("provisioning_status", "active")),
    false
);
pub(crate) static ENDPOINT_GATEWAY: Kind = kind!(
    "endpoint_gateway",
    "Endpoint gateway",
    "endpoint_gateways",
    "endpoint_gateways",
    "endpoint_gateway",
    None,
    None,
    true
);
pub(crate) static ADDRESS_RANGE: Kind = kind!(
    "public_address_range",
    "Public address range",
    "public_address_ranges",
    "public_address_ranges",
    "public_address_range",
    None,
    None,
    true
);
pub(crate) static DEDICATED_HOST: Kind = kind!(
    "dedicated_host",
    "Dedicated host",
    "dedicated_hosts",
    "dedicated_hosts",
    "dedicated_host",
    None,
    None,
    true
);
pub(crate) static DEDICATED_GROUP: Kind = kind!(
    "dedicated_host_group",
    "Dedicated host group",
    "dedicated_host_groups",
    "dedicated_host/groups",
    "dedicated_host_group",
    None,
    None,
    true
);
pub(crate) static PLACEMENT: Kind = kind!(
    "placement_group",
    "Placement group",
    "placement_groups",
    "placement_groups",
    "placement_group",
    None,
    None,
    true
);
pub(crate) static IMAGE: Kind = kind!(
    "image",
    "Image",
    "images",
    "images",
    "image",
    None,
    Some(("status", "available")),
    true
);

pub(crate) static SHARE: Kind = kind!(
    "share",
    "Share",
    "shares",
    "shares",
    "share",
    None,
    Some(("lifecycle_state", "stable")),
    true
);
pub(crate) static SHARE_TARGET: Kind = kind!(
    "share_mount_target",
    "Share mount target",
    "share_mount_targets",
    "mount_targets",
    "share_mount_target",
    Some(("share_id", &SHARE)),
    Some(("lifecycle_state", "stable")),
    false
);
pub(crate) static SHARE_SNAPSHOT: Kind = kind!(
    "share_snapshot",
    "Share snapshot",
    "share_snapshots",
    "snapshots",
    "share_snapshot",
    Some(("share_id", &SHARE)),
    Some(("lifecycle_state", "stable")),
    true
);

pub(crate) static VNI: Kind = kind!(
    "virtual_network_interface",
    "Virtual network interface",
    "virtual_network_interfaces",
    "virtual_network_interfaces",
    "virtual_network_interface",
    None,
    Some(("lifecycle_state", "stable")),
    true
);

static KINDS: [&Kind; 40] = [
    &VPC,
    &PREFIX,
    &TABLE,
    &SUBNET,
    &SG,
    &SG_RULE,
    &ACL,
    &ACL_RULE,
    &PGW,
    &FIP,
    &KEY,
    &VOLUME,
    &INSTANCE,
    &LB,
    &POOL,
    &LISTENER,
    &SNAPSHOT,
    &FLOW_LOG,
    &TEMPLATE,
    &IG,
    &IG_MANAGER,
    &IG_POLICY,
    &IG_ACTION,
    &IG_MEMBERSHIP,
    &VPN_GATEWAY,
    &VPN_CONNECTION,
    &IKE,
    &IPSEC,
    &LB_POLICY,
    &LB_RULE,
    &ENDPOINT_GATEWAY,
    &ADDRESS_RANGE,
    &DEDICATED_HOST,
    &DEDICATED_GROUP,
    &PLACEMENT,
    &IMAGE,
    &SHARE,
    &SHARE_TARGET,
    &SHARE_SNAPSHOT,
    &VNI,
];

/// Fields whose value is a reference to another resource, and the kind it names.
static REFS: [(&str, &Kind); 11] = [
    ("vpc", &VPC),
    ("subnet", &SUBNET),
    ("network_acl", &ACL),
    ("routing_table", &TABLE),
    ("public_gateway", &PGW),
    ("default_pool", &POOL),
    ("volume", &VOLUME),
    ("instance", &INSTANCE),
    ("floating_ip", &FIP),
    ("load_balancer", &LB),
    ("security_group", &SG),
];

pub struct Vpc {
    pub(crate) records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Vpc {
        records: Records::new(host),
    })
}

/// Request state shared by the handlers: the region and the base of `href`s.
pub(crate) struct Req<'a> {
    pub ctx: &'a RequestContext,
    pub input: &'a OpInput,
    pub region: String,
}

impl Req<'_> {
    pub fn base(&self) -> String {
        format!("https://{}.iaas.cloud.ibm.com/v1", self.region)
    }

    pub fn param(&self, k: &str) -> &str {
        self.input.param(k).unwrap_or_default()
    }

    pub fn zone(&self, name: &str) -> Value {
        json!({"name": name, "href": format!("{}/regions/{}/zones/{name}", self.base(), self.region)})
    }
}

pub(crate) fn invalid(msg: impl Into<String>) -> CloudError {
    records::invalid(msg).with_code("validation_invalid_argument")
}

/// The body with fields starting with `_` (MCLE's own bookkeeping) removed.
pub(crate) fn view(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| !k.starts_with('_'))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        v => v.clone(),
    }
}

pub(crate) fn id_of(v: &Value) -> Option<&str> {
    v.get("id").and_then(Value::as_str).or_else(|| {
        v.get("crn")
            .or_else(|| v.get("href"))
            .and_then(Value::as_str)
            .and_then(|s| s.rsplit([':', '/']).next())
    })
}

impl Vpc {
    pub(crate) fn get(&self, r: &Req, kind: &Kind, id: &str) -> Result<Value, CloudError> {
        self.records.get(r.ctx, &kind.store, id)
    }

    pub(crate) fn find(&self, r: &Req, kind: &Kind, id: &str) -> Option<Value> {
        self.records.find(r.ctx, &kind.store, id)
    }

    pub(crate) fn all(&self, r: &Req, kind: &Kind) -> Vec<Value> {
        let mut v = self.records.all(r.ctx, &kind.store);
        v.sort_by(|a, b| a["created_at"].as_str().cmp(&b["created_at"].as_str()));
        v
    }

    pub(crate) fn children(&self, r: &Req, kind: &Kind, parent: &str) -> Vec<Value> {
        self.all(r, kind)
            .into_iter()
            .filter(|c| c["_parent"] == parent)
            .collect()
    }

    pub(crate) fn put(&self, r: &Req, kind: &Kind, v: &Value) -> Result<(), CloudError> {
        self.records
            .put(r.ctx, &kind.store, v["id"].as_str().unwrap_or_default(), v)
    }

    pub(crate) fn remove(&self, r: &Req, kind: &Kind, id: &str) -> Result<Value, CloudError> {
        self.records.delete(r.ctx, &kind.store, id)
    }

    pub(crate) fn remove_children(
        &self,
        r: &Req,
        kind: &Kind,
        parent: &str,
    ) -> Result<(), CloudError> {
        for c in self.children(r, kind, parent) {
            self.remove(r, kind, c["id"].as_str().unwrap_or_default())?;
        }
        Ok(())
    }

    /// `{id, crn, href, name, resource_type}` of a stored resource.
    pub(crate) fn reference(&self, v: &Value) -> Value {
        let mut m = Map::new();
        for k in ["id", "crn", "href", "name", "resource_type"] {
            if let Some(x) = v.get(k).filter(|x| !x.is_null()) {
                m.insert(k.into(), x.clone());
            }
        }
        Value::Object(m)
    }

    /// The stored resource a request's reference names.
    pub(crate) fn resolve(&self, r: &Req, kind: &Kind, v: &Value) -> Result<Value, CloudError> {
        let id = id_of(v).ok_or_else(|| invalid(format!("{} is required", kind.noun)))?;
        self.get(r, kind, id)
    }

    /// Replaces request references (`{"id": ...}`) in known fields by full references.
    pub(crate) fn expand(&self, r: &Req, body: &mut Map<String, Value>) -> Result<(), CloudError> {
        for (field, kind) in REFS {
            if let Some(v) = body.get(field).filter(|v| v.is_object()) {
                let target = self.resolve(r, kind, v)?;
                body.insert(field.into(), self.reference(&target));
            }
        }
        if let Some(z) = body.get("zone").and_then(|z| z["name"].as_str()) {
            let z = r.zone(z);
            body.insert("zone".into(), z);
        }
        Ok(())
    }

    pub(crate) fn resource_group(&self, r: &Req, body: &Map<String, Value>) -> Value {
        let id = body
            .get("resource_group")
            .and_then(id_of)
            .map(str::to_string)
            .unwrap_or_else(|| records::scope(r.ctx).1);
        json!({"id": id, "href": format!("https://resource-controller.cloud.ibm.com/v2/resource_groups/{id}"),
            "name": if id == mcle_cloud_ibm::DEFAULT_RESOURCE_GROUP { "Default" } else { "mcle" }})
    }

    /// A new resource of `kind` with the fields every VPC resource has; `parent` for nested kinds.
    pub(crate) fn skeleton(
        &self,
        r: &Req,
        kind: &Kind,
        mut body: Map<String, Value>,
        parent: Option<&str>,
    ) -> Result<Map<String, Value>, CloudError> {
        let id = format!("r006-{}", self.records.uuid());
        let name = body
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("mcle-{}-{}", kind.rtype.replace('_', "-"), &id[5..13]));
        if let Some(n) = body.get("name").and_then(Value::as_str) {
            let dup = self
                .all(r, kind)
                .iter()
                .any(|o| o["name"] == n && parent.is_none_or(|p| o["_parent"] == p));
            if dup {
                return Err(
                    conflict(format!("{} name {n} is already in use", kind.store.noun))
                        .with_code("validation_unique_failed"),
                );
            }
        }
        self.expand(r, &mut body)?;
        let href = match (parent, kind.parent) {
            // Two levels down, the collection is the request's own path.
            (Some(_), Some((_, pk))) if pk.parent.is_some() => format!(
                "{}/{}/{id}",
                r.base(),
                r.input.path.trim_start_matches("/v1/")
            ),
            (Some(p), Some((_, pk))) => format!("{}/{}/{p}/{}/{id}", r.base(), pk.path, kind.path),
            _ => format!("{}/{}/{id}", r.base(), kind.path),
        };
        body.insert("id".into(), json!(id));
        body.insert("name".into(), json!(name));
        body.insert("href".into(), json!(href));
        body.insert("created_at".into(), json!(self.records.now()));
        body.insert("resource_type".into(), json!(kind.rtype));
        if kind.crn {
            let loc = body
                .get("zone")
                .and_then(|z| z["name"].as_str())
                .map_or_else(|| r.region.clone(), str::to_string);
            body.insert(
                "crn".into(),
                json!(records::crn(
                    r.ctx,
                    "is",
                    &loc,
                    "",
                    kind.rtype.replace('_', "-").as_str(),
                    &id
                )),
            );
            let rg = self.resource_group(r, &body);
            body.insert("resource_group".into(), rg);
        }
        if let Some((f, v)) = kind.status {
            body.insert(f.into(), json!(v));
        }
        if let Some(p) = parent {
            body.insert("_parent".into(), json!(p));
        }
        Ok(body)
    }

    fn parent(&self, r: &Req, kind: &Kind) -> Result<Option<String>, CloudError> {
        let Some((p, pk)) = kind.parent else {
            return Ok(None);
        };
        let id = r.param(p).to_string();
        self.owned(r, pk, &id)?;
        Ok(Some(id))
    }

    /// The nested resource `id`, `404` unless it belongs to the request's parent.
    pub(crate) fn owned(&self, r: &Req, kind: &Kind, id: &str) -> Result<Value, CloudError> {
        let v = self.get(r, kind, id)?;
        if let Some((p, pk)) = kind.parent {
            if v["_parent"] != r.param(p) {
                return Err(not_found(kind.store.noun, id));
            }
            self.owned(r, pk, r.param(p))?;
        }
        Ok(v)
    }

    /// Removes a record and everything nested under it.
    pub(crate) fn cascade(&self, r: &Req, kind: &Kind, id: &str) -> Result<(), CloudError> {
        for child in KINDS.iter().chain([&&MEMBER, &&RESERVED_IP]) {
            if child.parent.is_some_and(|(_, p)| std::ptr::eq(p, kind)) {
                for c in self.children(r, child, id) {
                    self.cascade(r, child, c["id"].as_str().unwrap_or_default())?;
                }
            }
        }
        self.remove(r, kind, id)?;
        Ok(())
    }

    fn list(&self, r: &Req, kind: &Kind) -> Result<OpOutput, CloudError> {
        let parent = self.parent(r, kind)?;
        if std::ptr::eq(kind, &ACL_RULE) {
            let rules = self.acl_rules(r, parent.as_deref().unwrap_or_default());
            return Ok(page(r, kind.path, rules));
        }
        let q = |k: &str| r.input.query(k);
        let items: Vec<Value> = self
            .all(r, kind)
            .into_iter()
            .filter(|v| parent.as_deref().is_none_or(|p| v["_parent"] == p))
            .filter(|v| q("name").is_none_or(|n| v["name"] == n))
            .filter(|v| q("vpc.id").is_none_or(|n| v["vpc"]["id"] == n))
            .filter(|v| q("zone.name").is_none_or(|n| v["zone"]["name"] == n))
            .filter(|v| q("resource_group.id").is_none_or(|n| v["resource_group"]["id"] == n))
            .filter(|v| {
                q("is_default").is_none_or(|n| v["is_default"].as_bool() == Some(n == "true"))
            })
            .map(|v| self.render(r, kind, &v))
            .collect();
        let mut items = items;
        if std::ptr::eq(kind, &IMAGE) {
            let public = statics::image_list(r);
            items.extend(
                public
                    .into_iter()
                    .filter(|v| q("name").is_none_or(|n| v["name"] == n))
                    .filter(|_| q("visibility") != Some("private")),
            );
        }
        let key = kind.path.rsplit('/').next().unwrap_or(kind.path);
        Ok(page(r, key, items))
    }

    /// A stored resource as the API returns it, with the parts other records hold.
    pub(crate) fn render(&self, r: &Req, kind: &Kind, v: &Value) -> Value {
        let mut out = view(v);
        let id = v["id"].as_str().unwrap_or_default();
        if std::ptr::eq(kind, &SG) {
            out["rules"] = json!(self
                .children(r, &SG_RULE, id)
                .iter()
                .map(view)
                .collect::<Vec<_>>());
        } else if std::ptr::eq(kind, &ACL) {
            out["rules"] = json!(self.acl_rules(r, id));
            out["subnets"] = json!(self
                .all(r, &SUBNET)
                .iter()
                .filter(|s| s["network_acl"]["id"] == id)
                .map(|s| self.reference(s))
                .collect::<Vec<_>>());
        } else if std::ptr::eq(kind, &LB) {
            out["pools"] = json!(self
                .children(r, &POOL, id)
                .iter()
                .map(|p| self.reference(p))
                .collect::<Vec<_>>());
            out["listeners"] = json!(self
                .children(r, &LISTENER, id)
                .iter()
                .map(|p| self.reference(p))
                .collect::<Vec<_>>());
        } else if std::ptr::eq(kind, &TABLE) {
            out["subnets"] = json!(self
                .all(r, &SUBNET)
                .iter()
                .filter(|s| s["routing_table"]["id"] == id)
                .map(|s| self.reference(s))
                .collect::<Vec<_>>());
        } else if std::ptr::eq(kind, &ACL_RULE) {
            let parent = v["_parent"].as_str().unwrap_or_default();
            if let Some(x) = self
                .acl_rules(r, parent)
                .into_iter()
                .find(|x| x["id"] == id)
            {
                out = x;
            }
        } else if std::ptr::eq(kind, &POOL) {
            out["members"] = json!(self
                .children(r, &MEMBER, id)
                .iter()
                .map(|m| json!({"id": m["id"], "href": m["href"]}))
                .collect::<Vec<_>>());
        } else if std::ptr::eq(kind, &IG) {
            out = self.render_group(r, v);
        } else if std::ptr::eq(kind, &IG_MANAGER) {
            for (field, k) in [("policies", &IG_POLICY), ("actions", &IG_ACTION)] {
                out[field] = json!(self
                    .children(r, k, id)
                    .iter()
                    .map(|c| self.reference(c))
                    .collect::<Vec<_>>());
            }
        } else if std::ptr::eq(kind, &LISTENER) {
            out["policies"] = json!(self
                .children(r, &LB_POLICY, id)
                .iter()
                .map(|p| json!({"id": p["id"], "href": p["href"]}))
                .collect::<Vec<_>>());
        } else if std::ptr::eq(kind, &LB_POLICY) {
            out["rules"] = json!(self
                .children(r, &LB_RULE, id)
                .iter()
                .map(|p| json!({"id": p["id"], "href": p["href"]}))
                .collect::<Vec<_>>());
        } else if std::ptr::eq(kind, &VPN_GATEWAY) {
            out["connections"] = json!(self
                .children(r, &VPN_CONNECTION, id)
                .iter()
                .map(|c| self.reference(c))
                .collect::<Vec<_>>());
        } else if std::ptr::eq(kind, &IKE) {
            out["connections"] = json!(self.connections_using(r, "ike_policy", id));
        } else if std::ptr::eq(kind, &IPSEC) {
            out["connections"] = json!(self.connections_using(r, "ipsec_policy", id));
        } else if std::ptr::eq(kind, &DEDICATED_GROUP) {
            out["dedicated_hosts"] = json!(self
                .all(r, &DEDICATED_HOST)
                .iter()
                .filter(|h| h["group"]["id"] == id)
                .map(|h| self.reference(h))
                .collect::<Vec<_>>());
        } else if std::ptr::eq(kind, &SHARE) {
            out["mount_targets"] = json!(self
                .children(r, &SHARE_TARGET, id)
                .iter()
                .map(|c| self.reference(c))
                .collect::<Vec<_>>());
            out["snapshot_count"] = json!(self.children(r, &SHARE_SNAPSHOT, id).len());
        } else if std::ptr::eq(kind, &PREFIX) {
            let has = self.all(r, &SUBNET).iter().any(|s| s["_prefix"] == id);
            out["has_subnets"] = json!(has);
        }
        out
    }

    fn create(&self, r: &Req, kind: &Kind) -> Result<OpOutput, CloudError> {
        let parent = self.parent(r, kind)?;
        let body = r.input.body.as_object().cloned().unwrap_or_default();
        let v = match kind.store.key {
            "vpc.vpc" => self.create_vpc(r, body)?,
            "vpc.subnet" => self.create_subnet(r, body)?,
            "vpc.security_group" => self.create_sg(r, body)?,
            "vpc.security_group_rule" => {
                self.create_sg_rule(r, body, parent.as_deref().unwrap_or_default())?
            }
            "vpc.network_acl" => self.create_acl(r, body)?,
            "vpc.network_acl_rule" => {
                self.create_acl_rule(r, body, parent.as_deref().unwrap_or_default())?
            }
            "vpc.public_gateway" => self.create_pgw(r, body)?,
            "vpc.floating_ip" => self.create_fip(r, body)?,
            "vpc.vpc_address_prefix" => {
                self.create_prefix(r, body, parent.as_deref().unwrap_or_default(), false)?
            }
            "vpc.vpc_routing_table" => {
                self.create_table(r, body, parent.as_deref().unwrap_or_default(), false)?
            }
            "vpc.key" => self.create_key(r, body)?,
            "vpc.volume" => self.create_volume(r, body)?,
            "vpc.instance" => match body.get("source_template").cloned() {
                Some(t) => self.create_instance(r, self.expand_template(r, &t, &body)?)?,
                None => self.create_instance(r, body)?,
            },
            "vpc.snapshot" => self.create_snapshot(r, body)?,
            "vpc.flow_log_collector" => self.create_flow_log(r, body)?,
            "vpc.instance_template" => self.create_template(r, body)?,
            "vpc.load_balancer" => self.create_lb(r, body)?,
            "vpc.load_balancer_pool" => {
                self.create_pool(r, body, parent.as_deref().unwrap_or_default())?
            }
            "vpc.load_balancer_listener" => {
                self.create_listener(r, body, parent.as_deref().unwrap_or_default())?
            }
            "vpc.instance_group" => self.create_group(r, body)?,
            "vpc.instance_group_manager" => {
                self.create_manager(r, body, parent.as_deref().unwrap_or_default())?
            }
            "vpc.instance_group_manager_policy" => {
                self.create_policy(r, body, parent.as_deref().unwrap_or_default())?
            }
            "vpc.instance_group_manager_action" => {
                self.create_action(r, body, parent.as_deref().unwrap_or_default())?
            }
            "vpc.vpn_gateway" => self.create_vpn_gateway(r, body)?,
            "vpc.vpn_gateway_connection" => {
                self.create_vpn_connection(r, body, parent.as_deref().unwrap_or_default())?
            }
            "vpc.ike_policy" | "vpc.ipsec_policy" => self.create_security_policy(
                r,
                if kind.noun == IKE.noun { &IKE } else { &IPSEC },
                body,
            )?,
            "vpc.load_balancer_listener_policy" => {
                self.create_lb_policy(r, body, parent.as_deref().unwrap_or_default())?
            }
            "vpc.load_balancer_listener_policy_rule" => {
                self.create_lb_rule(r, body, parent.as_deref().unwrap_or_default())?
            }
            "vpc.endpoint_gateway" => self.create_endpoint_gateway(r, body)?,
            "vpc.public_address_range" => self.create_address_range(r, body)?,
            "vpc.dedicated_host" => self.create_host(r, body)?,
            "vpc.dedicated_host_group" => self.create_host_group(r, body)?,
            "vpc.placement_group" => self.create_placement_group(r, body)?,
            "vpc.image" => self.create_image(r, body)?,
            "vpc.share" => self.create_share(r, body)?,
            "vpc.share_mount_target" => {
                self.create_share_target(r, body, parent.as_deref().unwrap_or_default())?
            }
            "vpc.share_snapshot" => {
                self.create_share_snapshot(r, body, parent.as_deref().unwrap_or_default())?
            }
            _ => return Err(CloudError::not_implemented("vpc", kind.noun)),
        };
        Ok(OpOutput::json_status(201, self.render(r, kind, &v)))
    }

    fn update(&self, r: &Req, kind: &Kind, id: &str) -> Result<OpOutput, CloudError> {
        match kind.store.key {
            "vpc.ike_policy" => return self.update_security_policy(r, &IKE, id),
            "vpc.ipsec_policy" => return self.update_security_policy(r, &IPSEC, id),
            _ => {}
        }
        let patch = r.input.body.as_object().cloned().unwrap_or_default();
        self.update_with(r, kind, id, patch)
    }

    fn update_with(
        &self,
        r: &Req,
        kind: &Kind,
        id: &str,
        mut patch: Map<String, Value>,
    ) -> Result<OpOutput, CloudError> {
        self.owned(r, kind, id)?;
        for k in ["id", "crn", "href", "created_at", "resource_type"] {
            patch.remove(k);
        }
        if let Some(n) = patch.get("name").and_then(Value::as_str) {
            let parent = self.get(r, kind, id)?["_parent"].clone();
            if self
                .all(r, kind)
                .iter()
                .any(|o| o["name"] == n && o["id"] != id && o["_parent"] == parent)
            {
                return Err(conflict(format!(
                    "{} name {n} is already in use",
                    kind.store.noun
                )));
            }
        }
        self.expand(r, &mut patch)?;
        let (v, ()) = self.records.modify(r.ctx, &kind.store, id, |b| {
            records::merge(b, &Value::Object(patch));
            Ok(())
        })?;
        Ok(OpOutput::json(self.render(r, kind, &v)))
    }

    fn delete(&self, r: &Req, kind: &Kind, id: &str) -> Result<OpOutput, CloudError> {
        let v = self.owned(r, kind, id)?;
        self.check_delete(r, kind, &v)?;
        match kind.store.key {
            "vpc.vpc" => self.delete_vpc(r, &v)?,
            "vpc.instance" => self.delete_instance(r, &v)?,
            "vpc.public_gateway" => self.delete_pgw(r, &v)?,
            "vpc.subnet" => {
                self.remove_children(r, &RESERVED_IP, id)?;
                self.remove(r, kind, id)?;
            }
            "vpc.security_group" | "vpc.network_acl" => {
                let rk = if kind.store.key == "vpc.security_group" {
                    &SG_RULE
                } else {
                    &ACL_RULE
                };
                for c in self.children(r, rk, id) {
                    self.remove(r, rk, c["id"].as_str().unwrap_or_default())?;
                }
                self.remove(r, kind, id)?;
            }
            "vpc.instance_group" => self.drop_group(r, &v)?,
            _ => self.cascade(r, kind, id)?,
        }
        Ok(OpOutput::empty(if std::ptr::eq(kind, &LB) {
            202
        } else {
            204
        }))
    }

    /// `409` while other resources still use `v`.
    fn check_delete(&self, r: &Req, kind: &Kind, v: &Value) -> Result<(), CloudError> {
        let id = v["id"].as_str().unwrap_or_default();
        if matches!(
            kind.store.key,
            "vpc.instance_template" | "vpc.subnet" | "vpc.load_balancer" | "vpc.load_balancer_pool"
        ) {
            self.check_group_use(r, id)?;
        }
        let users: Vec<(&Kind, &str)> = match kind.store.key {
            "vpc.vpc" => vec![
                (&SUBNET, "vpc"),
                (&INSTANCE, "vpc"),
                (&PGW, "vpc"),
                (&SHARE_TARGET, "vpc"),
            ],
            "vpc.subnet" => vec![
                (&INSTANCE, "_subnets"),
                (&LB, "_subnets"),
                (&VPN_GATEWAY, "subnet"),
                (&VNI, "subnet"),
            ],
            "vpc.public_gateway" => vec![(&SUBNET, "public_gateway")],
            "vpc.network_acl" => vec![(&SUBNET, "network_acl")],
            "vpc.vpc_routing_table" => vec![(&SUBNET, "routing_table")],
            "vpc.load_balancer_pool" => vec![(&LISTENER, "default_pool")],
            "vpc.volume" => vec![(&INSTANCE, "_volumes")],
            "vpc.ike_policy" => vec![(&VPN_CONNECTION, "ike_policy")],
            "vpc.ipsec_policy" => vec![(&VPN_CONNECTION, "ipsec_policy")],
            "vpc.dedicated_host_group" => vec![(&DEDICATED_HOST, "group")],
            _ => vec![],
        };
        for (uk, field) in users {
            let used = self.all(r, uk).iter().any(|u| match &u[field] {
                Value::Array(a) => a.iter().any(|x| x == id),
                o => o["id"] == id,
            });
            if used {
                return Err(conflict(format!(
                    "{} {id} is in use by a {}",
                    kind.store.noun, uk.store.noun
                ))
                .with_code(format!("{}_in_use", kind.rtype)));
            }
        }
        if std::ptr::eq(kind, &FIP) {
            self.check_fip_delete(v)?;
        }
        if v["is_default"] == true && !std::ptr::eq(kind, &PREFIX) {
            return Err(conflict(format!(
                "The default {} of a VPC cannot be deleted",
                kind.store.noun
            ))
            .with_code("cannot_delete_default"));
        }
        if std::ptr::eq(kind, &SG) || std::ptr::eq(kind, &ACL) {
            let vpc = self.find(r, &VPC, v["vpc"]["id"].as_str().unwrap_or_default());
            let field = if std::ptr::eq(kind, &SG) {
                "default_security_group"
            } else {
                "default_network_acl"
            };
            if vpc.is_some_and(|p| p[field]["id"] == id) {
                return Err(conflict(format!(
                    "The default {} of a VPC cannot be deleted",
                    kind.store.noun
                ))
                .with_code("cannot_delete_default"));
            }
        }
        Ok(())
    }

    fn handle(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        if let Some(out) = self.special(r, op)? {
            return Ok(out);
        }
        let (verb, noun) = op.split_once('_').unwrap_or((op, ""));
        let kind = KINDS
            .iter()
            .find(|k| {
                if verb == "list" {
                    k.plural == noun
                } else {
                    k.noun == noun
                }
            })
            .ok_or_else(|| CloudError::not_implemented("vpc", op))?;
        let id = r.param("id").to_string();
        match verb {
            "list" => self.list(r, kind),
            "create" => self.create(r, kind),
            "get" => Ok(OpOutput::json(self.render(
                r,
                kind,
                &self.owned(r, kind, &id)?,
            ))),
            "update" => match kind.store.key {
                "vpc.instance_group" => self.update_group(r, &id),
                "vpc.instance_group_manager" => self.update_manager(r, kind, &id),
                "vpc.load_balancer_listener_policy" => self.update_lb_policy(r, &id),
                "vpc.public_address_range" => self.update_address_range(r, &id),
                key @ ("vpc.share" | "vpc.share_mount_target" | "vpc.share_snapshot") => {
                    self.update_share_resource(r, key, &id)
                }
                _ => self.update(r, kind, &id),
            },
            "delete" => self.delete(r, kind, &id),
            _ => Err(CloudError::not_implemented("vpc", op)),
        }
    }

    /// Operations outside the create/list/get/update/delete pattern.
    fn special(&self, r: &Req, op: &str) -> Result<Option<OpOutput>, CloudError> {
        let id = r.param("id").to_string();
        Ok(Some(match op {
            "list_regions" => statics::regions(r),
            "delete_share" | "delete_share_mount_target" | "delete_share_snapshot" => {
                self.delete_share_resource(r, op, &id)?
            }
            "list_region_zones" => statics::zones(r, r.param("region_name"))?,
            "get_image" if self.find(r, &IMAGE, &id).is_none() => statics::image(r, &id)?,
            "list_instance_profiles" => statics::instance_profiles(r),
            "get_instance_profile" => statics::instance_profile(r, r.param("name"))?,
            "list_volume_profiles" => statics::volume_profiles(r),
            "list_load_balancer_profiles" => statics::lb_profiles(r),
            "get_vpc_default_network_acl"
            | "get_vpc_default_security_group"
            | "get_vpc_default_routing_table" => {
                let vpc = self.get(r, &VPC, &id)?;
                let (field, kind) = match op {
                    "get_vpc_default_network_acl" => ("default_network_acl", &ACL),
                    "get_vpc_default_security_group" => ("default_security_group", &SG),
                    _ => ("default_routing_table", &TABLE),
                };
                let d = self.get(r, kind, vpc[field]["id"].as_str().unwrap_or_default())?;
                OpOutput::json(self.render(r, kind, &d))
            }
            "set_subnet_public_gateway" | "unset_subnet_public_gateway" => {
                self.subnet_gateway(r, &id, op.starts_with("set"))?
            }
            "get_instance_initialization" => self.instance_initialization(r, &id)?,
            "create_instance_action" => self.instance_action(r)?,
            "list_instance_network_interfaces" | "get_instance_network_interface" => {
                self.instance_nics(r, op)?
            }
            "create_instance_volume_attachment"
            | "update_instance_volume_attachment"
            | "delete_instance_volume_attachment" => self.change_attachment(r, op)?,
            "list_instance_volume_attachments" | "get_instance_volume_attachment" => {
                self.instance_volumes(r, op)?
            }
            "list_subnet_reserved_ips" | "get_subnet_reserved_ip" => {
                self.subnet_reserved_ips(r, op)?
            }
            "create_subnet_reserved_ip" => self.create_reserved_ip(r)?,
            "update_subnet_reserved_ip" | "delete_subnet_reserved_ip" => {
                self.change_reserved_ip(r, op)?
            }
            "list_load_balancer_pool_members"
            | "create_load_balancer_pool_member"
            | "get_load_balancer_pool_member"
            | "update_load_balancer_pool_member"
            | "delete_load_balancer_pool_member" => self.pool_members(r, op)?,
            "list_security_group_targets" | "get_security_group_target" => {
                self.security_group_targets(r, op)?
            }
            "create_security_group_target_binding" | "delete_security_group_target_binding" => {
                self.target_binding(r, op)?
            }
            "delete_instance_group_membership"
            | "delete_instance_group_memberships"
            | "delete_instance_group_load_balancer" => self.change_membership(r, op)?,
            "replace_load_balancer_pool_members" => self.replace_members(r)?,
            "list_endpoint_gateway_ips"
            | "get_endpoint_gateway_ip"
            | "add_endpoint_gateway_ip"
            | "remove_endpoint_gateway_ip" => self.endpoint_ips(r, op)?,
            "list_ike_policy_connections" | "list_ipsec_policy_connections" => {
                self.policy_connections(r, op)?
            }
            "list_dedicated_host_profiles" => self.host_profiles(r, None)?,
            "get_dedicated_host_profile" => self.host_profiles(r, Some(&id))?,
            _ if op.contains("_vpn_gateway_connections_") => self.vpn_cidrs(r, op)?,
            _ => return Ok(None),
        }))
    }
}

/// A VPC collection page: `{<collection>: [...], limit, first, total_count}`.
pub(crate) fn page(r: &Req, key: &str, items: Vec<Value>) -> OpOutput {
    let n = items.len();
    OpOutput::json(json!({
        key: items, "limit": 50, "total_count": n,
        "first": {"href": format!("{}/{}?limit=50", r.base(), r.input.path.trim_start_matches("/v1/"))},
    }))
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Vpc {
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
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let r = Req {
            ctx,
            region: records::region(ctx, &input),
            input: &input,
        };
        self.handle(&r, meta.name)
    }
}
