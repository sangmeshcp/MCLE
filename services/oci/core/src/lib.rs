#![forbid(unsafe_code)]

mod compute;
#[path = "../gen/mod.rs"]
pub mod gen;
mod pools;

use mcle_cloud_oci::ocid::{self, classify, invalid, one, Kind, Ocids};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const fn kind(
    noun: &'static str,
    plural: &'static str,
    param: &'static str,
    ocid: &'static str,
    ready: &'static str,
) -> Kind {
    Kind::new(noun, plural, param, ocid, ready)
}

pub(crate) const VCN: usize = 0;
pub(crate) const SUBNET: usize = 1;
const ROUTE_TABLE: usize = 5;
const SECURITY_LIST: usize = 6;
pub(crate) const NSG: usize = 7;
pub(crate) const IMAGE: usize = 18;
pub(crate) const CONSOLE_HISTORY: usize = 26;
pub(crate) const INSTANCE_CONFIGURATION: usize = 27;
pub(crate) const INSTANCE_POOL: usize = 28;
const DHCP: usize = 8;
const DRG: usize = 9;
const LPG: usize = 11;

const DRG_ATTACHMENT: usize = 10;
const RPC: usize = 13;

pub(crate) const INSTANCE: usize = 14;
pub(crate) const VNIC_ATTACHMENT: usize = 15;
pub(crate) const VNIC: usize = 16;
pub(crate) const PRIVATE_IP: usize = 17;
pub(crate) const BOOT_VOLUME: usize = 19;
pub(crate) const BOOT_VOLUME_ATTACHMENT: usize = 20;
pub(crate) const VOLUME: usize = 21;
pub(crate) const VOLUME_ATTACHMENT: usize = 22;
pub(crate) const BACKUP_ASSIGNMENT: usize = 23;

pub(crate) const VOLUME_BACKUP: usize = 24;
pub(crate) const BOOT_VOLUME_BACKUP: usize = 25;

pub(crate) static KINDS: [Kind; 29] = [
    kind("Vcn", "Vcns", "vcnId", "vcn", "AVAILABLE"),
    kind("Subnet", "Subnets", "subnetId", "subnet", "AVAILABLE"),
    kind(
        "InternetGateway",
        "InternetGateways",
        "igId",
        "internetgateway",
        "AVAILABLE",
    ),
    kind(
        "NatGateway",
        "NatGateways",
        "natGatewayId",
        "natgateway",
        "AVAILABLE",
    ),
    kind(
        "ServiceGateway",
        "ServiceGateways",
        "serviceGatewayId",
        "servicegateway",
        "AVAILABLE",
    ),
    kind(
        "RouteTable",
        "RouteTables",
        "rtId",
        "routetable",
        "AVAILABLE",
    ),
    kind(
        "SecurityList",
        "SecurityLists",
        "securityListId",
        "securitylist",
        "AVAILABLE",
    ),
    kind(
        "NetworkSecurityGroup",
        "NetworkSecurityGroups",
        "networkSecurityGroupId",
        "networksecuritygroup",
        "AVAILABLE",
    ),
    kind(
        "DhcpOptions",
        "DhcpOptions",
        "dhcpId",
        "dhcpoptions",
        "AVAILABLE",
    ),
    kind("Drg", "Drgs", "drgId", "drg", "AVAILABLE"),
    kind(
        "DrgAttachment",
        "DrgAttachments",
        "drgAttachmentId",
        "drgattachment",
        "ATTACHED",
    ),
    kind(
        "LocalPeeringGateway",
        "LocalPeeringGateways",
        "localPeeringGatewayId",
        "localpeeringgateway",
        "AVAILABLE",
    ),
    kind(
        "PublicIp",
        "PublicIps",
        "publicIpId",
        "publicip",
        "AVAILABLE",
    ),
    kind(
        "RemotePeeringConnection",
        "RemotePeeringConnections",
        "remotePeeringConnectionId",
        "remotepeeringconnection",
        "AVAILABLE",
    ),
    kind("Instance", "Instances", "instanceId", "instance", "RUNNING"),
    kind(
        "VnicAttachment",
        "VnicAttachments",
        "vnicAttachmentId",
        "vnicattachment",
        "ATTACHED",
    ),
    kind("Vnic", "Vnics", "vnicId", "vnic", "AVAILABLE"),
    kind(
        "PrivateIp",
        "PrivateIps",
        "privateIpId",
        "privateip",
        "AVAILABLE",
    ),
    kind("Image", "Images", "imageId", "image", "AVAILABLE"),
    kind(
        "BootVolume",
        "BootVolumes",
        "bootVolumeId",
        "bootvolume",
        "AVAILABLE",
    ),
    kind(
        "BootVolumeAttachment",
        "BootVolumeAttachments",
        "bootVolumeAttachmentId",
        "bootvolumeattachment",
        "ATTACHED",
    ),
    kind("Volume", "Volumes", "volumeId", "volume", "AVAILABLE"),
    kind(
        "VolumeAttachment",
        "VolumeAttachments",
        "volumeAttachmentId",
        "volumeattachment",
        "ATTACHED",
    ),
    kind(
        "VolumeBackupPolicyAssignment",
        "VolumeBackupPolicyAssignments",
        "policyAssignmentId",
        "volumebackuppolicyassignment",
        "ASSIGNED",
    ),
    kind(
        "VolumeBackup",
        "VolumeBackups",
        "volumeBackupId",
        "volumebackup",
        "AVAILABLE",
    ),
    kind(
        "BootVolumeBackup",
        "BootVolumeBackups",
        "bootVolumeBackupId",
        "bootvolumebackup",
        "AVAILABLE",
    ),
    kind(
        "ConsoleHistory",
        "ConsoleHistories",
        "instanceConsoleHistoryId",
        "consolehistory",
        "SUCCEEDED",
    ),
    kind(
        "InstanceConfiguration",
        "InstanceConfigurations",
        "instanceConfigurationId",
        "instanceconfiguration",
        "ACTIVE",
    ),
    kind(
        "InstancePool",
        "InstancePools",
        "instancePoolId",
        "instancepool",
        "RUNNING",
    ),
];

/// Resources that live in a VCN and block deleting it.
const VCN_CHILDREN: [usize; 7] = [SUBNET, 2, 3, 4, NSG, LPG, DRG_ATTACHMENT];

/// NSG rules are kept on the group's record under this key and never rendered.
const RULES: &str = "x-mcle-securityRules";

/// Core Services networking: VCNs and what lives in them. Records are shared with any service
/// that looks networking up (`mcle_cloud_oci::ocid`).
pub struct Core {
    pub(crate) ocids: Ocids,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Core {
        ocids: Ocids::new(host),
    })
}

fn services(region: &str) -> Vec<Value> {
    let key = region_key(region).to_ascii_lowercase();
    vec![
        json!({
            "id": format!("ocid1.service.oc1.{region}.all-services"),
            "name": format!("All {} Services In Oracle Services Network", key.to_ascii_uppercase()),
            "cidrBlock": format!("all-{key}-services-in-oracle-services-network"),
            "description": "All services in the Oracle Services Network",
        }),
        json!({
            "id": format!("ocid1.service.oc1.{region}.objectstorage"),
            "name": format!("OCI {} Object Storage", key.to_ascii_uppercase()),
            "cidrBlock": format!("oci-{key}-objectstorage"),
            "description": "Object Storage",
        }),
    ]
}

/// Region key used in service CIDR labels (`us-ashburn-1` → `IAD`).
fn region_key(region: &str) -> &'static str {
    match region {
        "us-phoenix-1" => "PHX",
        "uk-london-1" => "LHR",
        "eu-frankfurt-1" => "FRA",
        _ => "IAD",
    }
}

/// The first usable address of an IPv4 CIDR (`10.0.1.0/24` → `10.0.1.1`).
pub(crate) fn router_ip(cidr: &str) -> String {
    let base = cidr.split('/').next().unwrap_or_default();
    let mut octets: Vec<u32> = base.split('.').filter_map(|o| o.parse().ok()).collect();
    if let Some(last) = octets.last_mut() {
        *last += 1;
    }
    octets
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(".")
}

fn set(body: &mut Map<String, Value>, k: &str, v: Value) {
    body.entry(k).or_insert(v);
}

fn str_of<'a>(body: &'a Map<String, Value>, k: &str) -> &'a str {
    body.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn body_of(out: &OpOutput) -> Option<&Value> {
    match &out.body {
        mcle_sdk::Body::Json(v) => Some(v),
        _ => None,
    }
}

fn hide_rules(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.remove(RULES);
    }
    v
}

impl Core {
    pub(crate) fn require(
        &self,
        ctx: &RequestContext,
        k: usize,
        id: &str,
    ) -> Result<Value, CloudError> {
        self.ocids.get(ctx, &KINDS[k], id)
    }

    fn fill(
        &self,
        ctx: &RequestContext,
        k: &Kind,
        body: &mut Map<String, Value>,
    ) -> Result<(), CloudError> {
        let region = Ocids::region(ctx);
        let vcn = match body.get("vcnId").and_then(Value::as_str) {
            Some(id) if k.noun != "Vcn" => Some(self.require(ctx, VCN, id)?),
            _ => None,
        };
        let display =
            |noun: &str| format!("{noun}{}", self.ocids.now().replace([':', '-', '.'], ""));
        match k.noun {
            "Vcn" => {
                let cidrs = match (body.get("cidrBlocks"), body.get("cidrBlock")) {
                    (Some(Value::Array(a)), _) if !a.is_empty() => a.clone(),
                    (_, Some(Value::String(c))) => vec![json!(c)],
                    _ => return Err(invalid("cidrBlock or cidrBlocks is required")),
                };
                body.insert("cidrBlock".into(), cidrs[0].clone());
                body.insert("cidrBlocks".into(), json!(cidrs));
                if let Some(label) = body.get("dnsLabel").and_then(Value::as_str) {
                    let domain = format!("{label}.oraclevcn.com");
                    body.insert("vcnDomainName".into(), json!(domain));
                }
                if body.get("isIpv6Enabled") == Some(&json!(true)) {
                    set(body, "ipv6CidrBlocks", json!(["2603:c020:4000:1100::/56"]));
                }
                set(body, "displayName", json!(display("vcn")));
                body.remove("isIpv6Enabled");
                body.remove("isOracleGuaAllocationEnabled");
                body.insert("byoipv6CidrBlocks".into(), json!([]));
            }
            "Subnet" => {
                let vcn = vcn.clone().ok_or_else(|| invalid("vcnId is required"))?;
                let cidr = str_of(body, "cidrBlock").to_string();
                if cidr.is_empty() {
                    return Err(invalid("cidrBlock is required"));
                }
                set(body, "routeTableId", vcn["defaultRouteTableId"].clone());
                set(
                    body,
                    "securityListIds",
                    json!([vcn["defaultSecurityListId"]]),
                );
                set(body, "dhcpOptionsId", vcn["defaultDhcpOptionsId"].clone());
                set(body, "prohibitPublicIpOnVnic", json!(false));
                let p = body["prohibitPublicIpOnVnic"].clone();
                set(body, "prohibitInternetIngress", p);
                set(body, "virtualRouterIp", json!(router_ip(&cidr)));
                set(body, "virtualRouterMac", json!("00:00:17:B6:4A:2B"));
                set(body, "displayName", json!(display("subnet")));
                if let (Some(label), Some(domain)) = (
                    body.get("dnsLabel").and_then(Value::as_str),
                    vcn["vcnDomainName"].as_str(),
                ) {
                    let d = format!("{label}.{domain}");
                    body.insert("subnetDomainName".into(), json!(d));
                }
                if body.get("ipv6CidrBlock").is_some() {
                    let c = body["ipv6CidrBlock"].clone();
                    set(body, "ipv6CidrBlocks", json!([c]));
                }
            }
            "InternetGateway" => {
                vcn.as_ref().ok_or_else(|| invalid("vcnId is required"))?;
                set(body, "isEnabled", json!(true));
                set(body, "displayName", json!(display("ig")));
            }
            "NatGateway" => {
                vcn.as_ref().ok_or_else(|| invalid("vcnId is required"))?;
                set(body, "blockTraffic", json!(false));
                set(body, "natIp", json!("129.213.10.17"));
                set(
                    body,
                    "publicIpId",
                    json!(self.ocids.new_ocid(ctx, "publicip")),
                );
                set(body, "displayName", json!(display("nat")));
            }
            "ServiceGateway" => {
                vcn.as_ref().ok_or_else(|| invalid("vcnId is required"))?;
                let known = services(&region);
                let wanted: Vec<Value> = body
                    .get("services")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut out = Vec::new();
                for s in wanted {
                    let id = s["serviceId"].as_str().unwrap_or_default();
                    let svc = known
                        .iter()
                        .find(|k| k["id"] == id)
                        .ok_or_else(|| ocid::not_found("Service", id))?;
                    out.push(json!({"serviceId": id, "serviceName": svc["name"]}));
                }
                body.insert("services".into(), json!(out));
                set(body, "blockTraffic", json!(false));
                set(body, "displayName", json!(display("sgw")));
            }
            "RouteTable" | "SecurityList" | "DhcpOptions" | "NetworkSecurityGroup" => {
                vcn.as_ref().ok_or_else(|| invalid("vcnId is required"))?;
                match k.noun {
                    "RouteTable" => set(body, "routeRules", json!([])),
                    "SecurityList" => {
                        set(body, "ingressSecurityRules", json!([]));
                        set(body, "egressSecurityRules", json!([]));
                    }
                    "DhcpOptions" => {
                        set(body, "options", json!([]));
                        set(body, "domainNameType", json!("CUSTOM_DOMAIN"));
                    }
                    _ => {
                        body.insert(RULES.into(), json!([]));
                    }
                }
                set(
                    body,
                    "displayName",
                    json!(display(&k.ocid.to_ascii_lowercase())),
                );
            }
            "Drg" => {
                let tables: Map<String, Value> = [
                    "vcn",
                    "ipsecTunnel",
                    "virtualCircuit",
                    "remotePeeringConnection",
                ]
                .iter()
                .map(|t| {
                    (
                        (*t).to_string(),
                        json!(self.ocids.new_ocid(ctx, "drgroutetable")),
                    )
                })
                .collect();
                set(body, "defaultDrgRouteTables", Value::Object(tables));
                set(
                    body,
                    "defaultExportDrgRouteDistributionId",
                    json!(self.ocids.new_ocid(ctx, "drgroutedistribution")),
                );
                set(body, "displayName", json!(display("drg")));
            }
            "DrgAttachment" => {
                let drg_id = str_of(body, "drgId").to_string();
                let drg = self.require(ctx, DRG, &drg_id)?;
                let vcn_id = body
                    .get("vcnId")
                    .or_else(|| body.get("networkDetails").and_then(|n| n.get("id")))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(v) = &vcn_id {
                    self.require(ctx, VCN, v)?;
                    body.insert("vcnId".into(), json!(v));
                    let details = body.entry("networkDetails").or_insert_with(|| json!({}));
                    details["type"] = json!("VCN");
                    details["id"] = json!(v);
                    if details.get("vcnRouteType").is_none() {
                        details["vcnRouteType"] = json!("SUBNET_CIDRS");
                    }
                }
                set(
                    body,
                    "drgRouteTableId",
                    drg["defaultDrgRouteTables"]["vcn"].clone(),
                );
                set(body, "compartmentId", drg["compartmentId"].clone());
                set(body, "isCrossTenancy", json!(false));
                set(body, "displayName", json!(display("drgattachment")));
            }
            "LocalPeeringGateway" => {
                vcn.as_ref().ok_or_else(|| invalid("vcnId is required"))?;
                set(body, "peeringStatus", json!("NEW"));
                set(body, "isCrossTenancyPeering", json!(false));
                set(body, "displayName", json!(display("lpg")));
            }
            "RemotePeeringConnection" => {
                self.require(ctx, DRG, str_of(body, "drgId"))?;
                set(body, "peeringStatus", json!("NEW"));
                set(body, "isCrossTenancyPeering", json!(false));
                set(body, "displayName", json!(display("rpc")));
            }
            "PublicIp" => {
                let lifetime = str_of(body, "lifetime").to_string();
                if lifetime != "RESERVED" && lifetime != "EPHEMERAL" {
                    return Err(invalid("lifetime must be RESERVED or EPHEMERAL"));
                }
                let n = self.ocids.new_ocid(ctx, "x");
                let tail: u32 = n.bytes().rev().take(2).map(u32::from).sum::<u32>() % 250 + 2;
                set(body, "ipAddress", json!(format!("150.136.18.{tail}")));
                set(body, "scope", json!("REGION"));
                set(body, "availabilityDomain", Value::Null);
                if body.get("privateIpId").and_then(Value::as_str).is_some() {
                    body.insert("lifecycleState".into(), json!("ASSIGNED"));
                    body.insert("assignedEntityType".into(), json!("PRIVATE_IP"));
                }
                set(body, "displayName", json!(display("publicip")));
            }
            _ => {}
        }
        if let Some(v) = &vcn {
            set(body, "compartmentId", v["compartmentId"].clone());
        }
        Ok(())
    }

    /// The default route table, security list and DHCP options every VCN starts with.
    fn create_defaults(&self, ctx: &RequestContext, vcn: &mut Value) -> Result<(), CloudError> {
        let base = |name: &str| {
            let mut m = Map::new();
            m.insert("compartmentId".into(), vcn["compartmentId"].clone());
            m.insert("vcnId".into(), vcn["id"].clone());
            m.insert(
                "displayName".into(),
                json!(format!(
                    "{name} for {}",
                    vcn["displayName"].as_str().unwrap_or_default()
                )),
            );
            m
        };
        let mut rt = base("Default Route Table");
        rt.insert("routeRules".into(), json!([]));
        let rt = self.ocids.create(ctx, &KINDS[ROUTE_TABLE], rt)?;

        let cidr = vcn["cidrBlock"].as_str().unwrap_or("0.0.0.0/0").to_string();
        let mut sl = base("Default Security List");
        sl.insert(
            "ingressSecurityRules".into(),
            json!([
                {"protocol": "6", "source": "0.0.0.0/0", "sourceType": "CIDR_BLOCK", "isStateless": false,
                 "tcpOptions": {"destinationPortRange": {"min": 22, "max": 22}}},
                {"protocol": "1", "source": "0.0.0.0/0", "sourceType": "CIDR_BLOCK", "isStateless": false,
                 "icmpOptions": {"type": 3, "code": 4}},
                {"protocol": "1", "source": cidr, "sourceType": "CIDR_BLOCK", "isStateless": false,
                 "icmpOptions": {"type": 3}},
            ]),
        );
        sl.insert(
            "egressSecurityRules".into(),
            json!([{"protocol": "all", "destination": "0.0.0.0/0", "destinationType": "CIDR_BLOCK", "isStateless": false}]),
        );
        let sl = self.ocids.create(ctx, &KINDS[SECURITY_LIST], sl)?;

        let mut dhcp = base("Default DHCP Options");
        dhcp.insert(
            "options".into(),
            json!([
                {"type": "DomainNameServer", "serverType": "VcnLocalPlusInternet", "customDnsServers": []},
                {"type": "SearchDomain", "searchDomainNames": [vcn["vcnDomainName"].as_str().unwrap_or("oraclevcn.com")]},
            ]),
        );
        dhcp.insert("domainNameType".into(), json!("CUSTOM_DOMAIN"));
        let dhcp = self.ocids.create(ctx, &KINDS[DHCP], dhcp)?;

        vcn["defaultRouteTableId"] = rt["id"].clone();
        vcn["defaultSecurityListId"] = sl["id"].clone();
        vcn["defaultDhcpOptionsId"] = dhcp["id"].clone();
        let rec = self
            .ocids
            .record(ctx, &KINDS[VCN], vcn["id"].as_str().unwrap_or_default())
            .ok_or_else(|| CloudError::internal("vcn vanished"))?;
        self.ocids.put(ctx, rec, vcn.clone())?;
        Ok(())
    }

    fn in_vcn(&self, ctx: &RequestContext, k: usize, vcn: &str) -> Vec<Value> {
        self.ocids
            .all(ctx, &KINDS[k], None)
            .into_iter()
            .filter(|v| v["vcnId"] == vcn)
            .collect()
    }

    fn delete_vcn(&self, ctx: &RequestContext, id: &str) -> Result<OpOutput, CloudError> {
        let vcn = self.require(ctx, VCN, id)?;
        for k in VCN_CHILDREN {
            if !self.in_vcn(ctx, k, id).is_empty() {
                return Err(ocid::conflict(format!(
                    "The Vcn {id} references the {} and cannot be deleted.",
                    KINDS[k].noun
                )));
            }
        }
        let defaults = [
            (ROUTE_TABLE, &vcn["defaultRouteTableId"]),
            (SECURITY_LIST, &vcn["defaultSecurityListId"]),
            (DHCP, &vcn["defaultDhcpOptionsId"]),
        ];
        for k in [ROUTE_TABLE, SECURITY_LIST, DHCP] {
            for v in self.in_vcn(ctx, k, id) {
                let is_default = defaults
                    .iter()
                    .any(|(dk, did)| *dk == k && **did == v["id"]);
                if !is_default {
                    return Err(ocid::conflict(format!(
                        "The Vcn {id} references the {} and cannot be deleted.",
                        KINDS[k].noun
                    )));
                }
            }
        }
        for (k, did) in defaults {
            if let Some(d) = did.as_str() {
                self.ocids.delete(ctx, &KINDS[k], d)?;
            }
        }
        self.ocids.delete(ctx, &KINDS[VCN], id)?;
        Ok(OpOutput::empty(204))
    }

    fn nsg_rules(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("networkSecurityGroupId").unwrap_or_default();
        if op == "ListNetworkSecurityGroupSecurityRules" {
            let nsg = self.require(ctx, NSG, id)?;
            let dir = input.query("direction");
            return Ok(OpOutput::json(Value::Array(
                nsg[RULES]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|r| dir.is_none_or(|d| r["direction"] == d))
                    .cloned()
                    .collect(),
            )));
        }
        let (_, out) = self.ocids.modify(ctx, &KINDS[NSG], id, |body| {
            let mut rules: Vec<Value> = body[RULES].as_array().cloned().unwrap_or_default();
            let out = match op {
                "AddNetworkSecurityGroupSecurityRules" => {
                    let mut added = Vec::new();
                    for r in input.body["securityRules"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                    {
                        let mut r = r;
                        let hex = self.ocids.new_ocid(ctx, "r");
                        r["id"] = json!(hex[hex.len() - 6..].to_ascii_uppercase());
                        r["isValid"] = json!(true);
                        r["timeCreated"] = json!(self.ocids.now());
                        if r["isStateless"].is_null() {
                            r["isStateless"] = json!(false);
                        }
                        added.push(r.clone());
                        rules.push(r);
                    }
                    json!({"securityRules": added})
                }
                "UpdateNetworkSecurityGroupSecurityRules" => {
                    let mut updated = Vec::new();
                    for u in input.body["securityRules"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                    {
                        let Some(r) = rules.iter_mut().find(|r| r["id"] == u["id"]) else {
                            return Err(ocid::not_found(
                                "SecurityRule",
                                u["id"].as_str().unwrap_or_default(),
                            ));
                        };
                        let created = r["timeCreated"].clone();
                        *r = u;
                        r["isValid"] = json!(true);
                        r["timeCreated"] = created;
                        updated.push(r.clone());
                    }
                    json!({"securityRules": updated})
                }
                _ => {
                    let ids: Vec<Value> = input.body["securityRuleIds"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    rules.retain(|r| !ids.contains(&r["id"]));
                    Value::Null
                }
            };
            body[RULES] = json!(rules);
            Ok(out)
        })?;
        Ok(if out.is_null() {
            OpOutput::empty(200)
        } else {
            OpOutput::json(out)
        })
    }

    fn connect_lpgs(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let id = input.param("localPeeringGatewayId").unwrap_or_default();
        let peer = input.body["peerId"].as_str().unwrap_or_default();
        let a = self.require(ctx, LPG, id)?;
        let b = self.require(ctx, LPG, peer)?;
        if a["peerId"].is_string() || b["peerId"].is_string() {
            return Err(invalid(
                "One of the local peering gateways is already peered.",
            ));
        }
        let cidr = |v: &Value| {
            self.require(ctx, VCN, v["vcnId"].as_str().unwrap_or_default())
                .map(|vcn| vcn["cidrBlock"].clone())
        };
        let (ca, cb) = (cidr(&a)?, cidr(&b)?);
        for (me, other, other_cidr) in [(id, peer, cb), (peer, id, ca)] {
            let patch = json!({
                "peeringStatus": "PEERED",
                "peeringStatusDetails": "Connected to a peer.",
                "peerId": other,
                "peerAdvertisedCidr": other_cidr,
                "peerAdvertisedCidrDetails": [other_cidr],
            });
            self.ocids.update(ctx, &KINDS[LPG], me, &patch)?;
        }
        Ok(OpOutput::empty(200))
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(out) = self.extended(ctx, op, input) {
            return out;
        }
        if let Some(out) = self.compute(ctx, op, input) {
            return out;
        }
        let region = Ocids::region(ctx);
        match op {
            "ListServices" => return Ok(OpOutput::json(Value::Array(services(&region)))),
            "GetService" => {
                let id = input.param("serviceId").unwrap_or_default();
                return services(&region)
                    .into_iter()
                    .find(|s| s["id"] == id)
                    .map(one)
                    .ok_or_else(|| ocid::not_found("Service", id));
            }
            "GetDrgRedundancyStatus" => {
                let id = input.param("drgId").unwrap_or_default();
                self.require(ctx, DRG, id)?;
                return Ok(OpOutput::json(json!({"id": id, "status": "NOT_AVAILABLE"})));
            }
            "RemoveExportDrgRouteDistribution" => {
                let id = input.param("drgAttachmentId").unwrap_or_default();
                let rec = self
                    .ocids
                    .record(ctx, &KINDS[DRG_ATTACHMENT], id)
                    .ok_or_else(|| ocid::not_found("DrgAttachment", id))?;
                let mut body = rec.body.clone();
                body["exportDrgRouteDistributionId"] = Value::Null;
                return self.ocids.put(ctx, rec, body).map(one);
            }
            "DeleteVcn" => return self.delete_vcn(ctx, input.param("vcnId").unwrap_or_default()),
            "ConnectLocalPeeringGateways" => return self.connect_lpgs(ctx, input),
            "GetPublicIpByIpAddress" => {
                let ip = input.body["ipAddress"].as_str().unwrap_or_default();
                return self
                    .ocids
                    .all(ctx, &KINDS[12], None)
                    .into_iter()
                    .find(|p| p["ipAddress"] == ip)
                    .map(one)
                    .ok_or_else(|| ocid::not_found("PublicIp", ip));
            }
            _ if op.contains("NetworkSecurityGroupSecurityRules") => {
                return self.nsg_rules(ctx, op, input)
            }
            _ => {}
        }
        if op == "DeleteDrg" {
            let id = input.param("drgId").unwrap_or_default();
            for k in [DRG_ATTACHMENT, RPC] {
                if self
                    .ocids
                    .all(ctx, &KINDS[k], None)
                    .iter()
                    .any(|v| v["drgId"] == id)
                {
                    return Err(ocid::conflict(format!(
                        "The Drg {id} is referenced by a {} and cannot be deleted.",
                        KINDS[k].noun
                    )));
                }
            }
        }
        if let Some((k, param, field)) = match op {
            "DeleteRouteTable" => Some((ROUTE_TABLE, "rtId", "routeTableId")),
            "DeleteSecurityList" => Some((SECURITY_LIST, "securityListId", "securityListIds")),
            "DeleteDhcpOptions" => Some((DHCP, "dhcpId", "dhcpOptionsId")),
            _ => None,
        } {
            let id = input.param(param).unwrap_or_default();
            let used = self.ocids.all(ctx, &KINDS[SUBNET], None).iter().any(|sn| {
                sn[field] == id
                    || sn[field]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v == id))
            });
            if used {
                return Err(ocid::conflict(format!(
                    "The {} {id} is referenced by a Subnet and cannot be deleted.",
                    KINDS[k].noun
                )));
            }
        }
        if op == "DeleteLocalPeeringGateway" {
            let id = input.param("localPeeringGatewayId").unwrap_or_default();
            if let Some(peer) = self.require(ctx, LPG, id)?["peerId"].as_str() {
                let patch = json!({"peeringStatus": "REVOKED", "peeringStatusDetails": "The peer was deleted."});
                let _ = self.ocids.update(ctx, &KINDS[LPG], peer, &patch);
            }
        }
        let fill = |k: &Kind, b: &mut Map<String, Value>| self.fill(ctx, k, b);
        let out = self
            .ocids
            .serve(ctx, &KINDS, op, input, &fill)
            .ok_or_else(|| CloudError::not_implemented("core", op))??;
        if op == "CreateVcn" {
            let mut vcn = body_of(&out).cloned().unwrap_or(Value::Null);
            self.create_defaults(ctx, &mut vcn)?;
            return Ok(one(vcn));
        }
        if matches!(classify(&KINDS, op), Some((_, k)) if k.noun == "NetworkSecurityGroup") {
            return Ok(match body_of(&out) {
                Some(Value::Array(a)) => {
                    OpOutput::json(Value::Array(a.iter().cloned().map(hide_rules).collect()))
                }
                Some(v) => one(hide_rules(v.clone())),
                None => out,
            });
        }
        Ok(out)
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Core {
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
        self.handle(ctx, meta.name, &input)
    }
}
