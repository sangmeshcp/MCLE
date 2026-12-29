//! Network ACL entries, DHCP options, VPC peering, flow logs, egress-only gateways and the
//! account's regions and attributes.

use crate::{filters, invalid, matches, strings, Ec2};
use mcle_sdk::{CloudError, CrudRecord, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

pub(crate) fn items(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        Value::Null => vec![],
        v => vec![v.clone()],
    }
}

fn number(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}

const REGIONS: [&str; 17] = [
    "ap-northeast-1",
    "ap-northeast-2",
    "ap-northeast-3",
    "ap-south-1",
    "ap-southeast-1",
    "ap-southeast-2",
    "ca-central-1",
    "eu-central-1",
    "eu-north-1",
    "eu-west-1",
    "eu-west-2",
    "eu-west-3",
    "sa-east-1",
    "us-east-1",
    "us-east-2",
    "us-west-1",
    "us-west-2",
];

/// One entry of a network ACL, as the request gives it.
fn acl_entry(b: &Value) -> Result<Value, CloudError> {
    let bad = |m: &str| invalid("InvalidParameterValue", m);
    let number_of = number(&b["RuleNumber"])
        .filter(|n| (1..=32766).contains(n))
        .ok_or_else(|| bad("RuleNumber must be between 1 and 32766"))?;
    let protocol = match b["Protocol"].as_str().unwrap_or_default() {
        "tcp" => "6",
        "udp" => "17",
        "icmp" => "1",
        "all" => "-1",
        p if p.parse::<i16>().is_ok_and(|n| (-1..=255).contains(&n)) => p,
        _ => return Err(bad("Invalid protocol")),
    };
    let action = b["RuleAction"].as_str().unwrap_or_default();
    if !matches!(action, "allow" | "deny") {
        return Err(bad("RuleAction must be allow or deny"));
    }
    let mut entry = json!({
        "RuleNumber": number_of, "Protocol": protocol, "RuleAction": action,
        "Egress": b["Egress"] == true || b["Egress"] == "true",
    });
    match (b["CidrBlock"].as_str(), b["Ipv6CidrBlock"].as_str()) {
        (Some(c), None) => entry["CidrBlock"] = json!(c),
        (None, Some(c)) => entry["Ipv6CidrBlock"] = json!(c),
        _ => return Err(bad("Give one of CidrBlock and Ipv6CidrBlock")),
    }
    if let Some(ports) = b.get("PortRange") {
        entry["PortRange"] = ports.clone();
    } else if matches!(protocol, "6" | "17") {
        return Err(invalid(
            "MissingParameter",
            "A TCP or UDP rule needs PortRange",
        ));
    }
    if let Some(icmp) = b.get("Icmp") {
        entry["IcmpTypeCode"] = icmp.clone();
    }
    Ok(entry)
}

impl Ec2 {
    /// Every subnet is associated with one network ACL: its VPC's default one unless replaced.
    pub(crate) fn sync_acl_associations(&self, ctx: &RequestContext) -> Result<(), CloudError> {
        let parent = Self::parent(ctx).1;
        let engine = self.generic.engine();
        let subnets = engine.list(&ctx.sandbox, "subnet", &parent);
        let acls = engine.list(&ctx.sandbox, "network_acl", &parent);
        let taken: Vec<String> = acls
            .iter()
            .flat_map(|a| items(&a.body["Associations"]))
            .filter_map(|a| a["SubnetId"].as_str().map(str::to_string))
            .collect();
        for acl in acls {
            let mut list = items(&acl.body["Associations"]);
            let before = list.len();
            list.retain(|a| subnets.iter().any(|s| a["SubnetId"] == s.name.as_str()));
            let mut changed = list.len() != before;
            if acl.body["IsDefault"] == true {
                for s in &subnets {
                    if s.body["VpcId"] == acl.body["VpcId"] && !taken.contains(&s.name) {
                        list.push(json!({
                            "NetworkAclAssociationId": self.id("aclassoc"),
                            "NetworkAclId": acl.name, "SubnetId": s.name,
                        }));
                        changed = true;
                    }
                }
            }
            if changed {
                let mut body = acl.body.clone();
                body["Associations"] = json!(list);
                self.save(ctx, acl, body)?;
            }
        }
        Ok(())
    }

    fn acl_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        if op == "ReplaceNetworkAclAssociation" {
            self.sync_acl_associations(ctx)?;
            let id = b["AssociationId"].as_str().unwrap_or_default();
            let target = self.need(
                ctx,
                "network_acl",
                b["NetworkAclId"].as_str().unwrap_or_default(),
            )?;
            let parent = Self::parent(ctx).1;
            let old = self
                .generic
                .engine()
                .list(&ctx.sandbox, "network_acl", &parent)
                .into_iter()
                .find(|a| {
                    items(&a.body["Associations"])
                        .iter()
                        .any(|x| x["NetworkAclAssociationId"] == id)
                })
                .ok_or_else(|| {
                    invalid(
                        "InvalidAssociationID.NotFound",
                        &format!("The association ID '{id}' does not exist"),
                    )
                })?;
            if old.body["VpcId"] != target.body["VpcId"] {
                return Err(invalid(
                    "InvalidParameterValue",
                    "The network ACL belongs to another VPC",
                ));
            }
            let mut moved = Value::Null;
            let mut list = items(&old.body["Associations"]);
            list.retain(|x| {
                let found = x["NetworkAclAssociationId"] == id;
                if found {
                    moved = x.clone();
                }
                !found
            });
            let mut body = old.body.clone();
            body["Associations"] = json!(list);
            let target_id = target.name.clone();
            self.save(ctx, old, body)?;
            let new = self.id("aclassoc");
            moved["NetworkAclAssociationId"] = json!(new);
            moved["NetworkAclId"] = json!(target_id);
            let target = self.need(ctx, "network_acl", &target_id)?;
            let mut body = target.body.clone();
            let mut list = items(&body["Associations"]);
            list.push(moved);
            body["Associations"] = json!(list);
            self.save(ctx, target, body)?;
            return Ok(self.render(ctx, "network_acl", &json!({ "NewAssociationId": new })));
        }
        let acl = self.need(
            ctx,
            "network_acl",
            b["NetworkAclId"].as_str().unwrap_or_default(),
        )?;
        let mut entries = items(&acl.body["Entries"]);
        let number_of = number(&b["RuleNumber"]);
        let egress = b["Egress"] == true || b["Egress"] == "true";
        let at = entries
            .iter()
            .position(|e| number(&e["RuleNumber"]) == number_of && e["Egress"] == egress);
        let missing = || {
            invalid(
                "InvalidNetworkAclEntry.NotFound",
                "The network ACL entry does not exist",
            )
        };
        match op {
            "CreateNetworkAclEntry" => {
                let entry = acl_entry(b)?;
                if at.is_some() {
                    return Err(invalid(
                        "NetworkAclEntryAlreadyExists",
                        "The network ACL entry already exists",
                    ));
                }
                entries.push(entry);
            }
            "ReplaceNetworkAclEntry" => {
                let entry = acl_entry(b)?;
                entries[at.ok_or_else(missing)?] = entry;
            }
            _ => {
                if number_of == Some(32767) {
                    return Err(invalid(
                        "InvalidParameterValue",
                        "The default rule cannot be deleted",
                    ));
                }
                entries.remove(at.ok_or_else(missing)?);
            }
        }
        entries.sort_by_key(|e| (e["Egress"] == true, number(&e["RuleNumber"])));
        let mut body = acl.body.clone();
        body["Entries"] = json!(entries);
        self.save(ctx, acl, body)?;
        Ok(self.render(ctx, "network_acl", &json!({"Return": true})))
    }

    fn dhcp_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const TY: &str = "dhcp_options";
        let b = &input.body;
        let id = b["DhcpOptionsId"].as_str().unwrap_or_default();
        let out = match op {
            "CreateDhcpOptions" => {
                let mut configurations = Vec::new();
                for c in items(&b["DhcpConfiguration"]) {
                    let key = c["Key"].as_str().unwrap_or_default();
                    if !matches!(
                        key,
                        "domain-name-servers"
                            | "domain-name"
                            | "ntp-servers"
                            | "netbios-name-servers"
                            | "netbios-node-type"
                            | "ipv6-address-preferred-lease-time"
                    ) {
                        return Err(invalid(
                            "InvalidParameterValue",
                            &format!("Value ({key}) for parameter name is invalid"),
                        ));
                    }
                    let values: Vec<Value> = strings(c.get("Value"))
                        .into_iter()
                        .map(|v| json!({ "Value": v }))
                        .collect();
                    configurations.push(json!({"Key": key, "Values": values}));
                }
                if configurations.is_empty() {
                    return Err(invalid(
                        "MissingParameter",
                        "The request must contain the parameter dhcpConfiguration",
                    ));
                }
                let id = self.id("dopt");
                let body = json!({
                    "DhcpOptionsId": id, "DhcpConfigurations": configurations,
                    "OwnerId": Self::parent(ctx).0, "Tags": Self::tags_for(input, "dhcp-options"),
                });
                self.create(ctx, TY, &id, body.clone())?;
                json!({ "DhcpOptions": body })
            }
            "AssociateDhcpOptions" => {
                if id != "default" {
                    self.need(ctx, TY, id)?;
                }
                let vpc = self.need(ctx, "vpc", b["VpcId"].as_str().unwrap_or_default())?;
                let mut body = vpc.body.clone();
                body["DhcpOptionsId"] = json!(id);
                self.save(ctx, vpc, body)?;
                json!({"Return": true})
            }
            _ => {
                let rec = self.need(ctx, TY, id)?;
                let parent = Self::parent(ctx).1;
                if self
                    .generic
                    .engine()
                    .list(&ctx.sandbox, "vpc", &parent)
                    .iter()
                    .any(|v| v.body["DhcpOptionsId"] == id)
                {
                    return Err(invalid(
                        "DependencyViolation",
                        &format!("The dhcpOptions '{id}' has dependencies and cannot be deleted."),
                    ));
                }
                self.generic.engine().delete(&ctx.sandbox, TY, &rec.id);
                json!({"Return": true})
            }
        };
        Ok(self.render(ctx, TY, &out))
    }

    /// The copy of a peering connection in one account and region.
    fn peering_at(&self, ctx: &RequestContext, side: &Value, id: &str) -> Option<CrudRecord> {
        let at = format!(
            "{}/{}/{id}",
            side["OwnerId"].as_str().unwrap_or_default(),
            side["Region"].as_str().unwrap_or_default()
        );
        self.generic
            .engine()
            .get(&ctx.sandbox, "vpc_peering_connection", &at)
    }

    fn peering_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const TY: &str = "vpc_peering_connection";
        let b = &input.body;
        let s = |k: &str| b[k].as_str().filter(|v| !v.is_empty()).map(str::to_string);
        let (account, parent) = Self::parent(ctx);
        let region = parent.rsplit('/').next().unwrap_or_default().to_string();
        if op == "CreateVpcPeeringConnection" {
            let vpc = self.need(ctx, "vpc", &s("VpcId").unwrap_or_default())?;
            let owner = s("PeerOwnerId").unwrap_or_else(|| account.clone());
            let peer_region = s("PeerRegion").unwrap_or_else(|| region.clone());
            let peer_id = s("PeerVpcId").unwrap_or_default();
            let peer = self.generic.engine().get(
                &ctx.sandbox,
                "vpc",
                &format!("{owner}/{peer_region}/{peer_id}"),
            );
            let Some(peer) = peer else {
                return Err(invalid(
                    "InvalidVpcID.NotFound",
                    &format!("The vpc ID '{peer_id}' does not exist"),
                ));
            };
            let id = self.id("pcx");
            let options = json!({
                "AllowDnsResolutionFromRemoteVpc": false,
                "AllowEgressFromLocalClassicLinkToRemoteVpc": false,
                "AllowEgressFromLocalVpcToRemoteClassicLink": false,
            });
            let body = json!({
                "VpcPeeringConnectionId": id,
                "RequesterVpcInfo": {"VpcId": vpc.name, "OwnerId": account, "Region": region,
                    "CidrBlock": vpc.body["CidrBlock"], "PeeringOptions": options},
                "AccepterVpcInfo": {"VpcId": peer_id, "OwnerId": owner, "Region": peer_region,
                    "CidrBlock": peer.body["CidrBlock"], "PeeringOptions": options},
                "Status": {"Code": "pending-acceptance", "Message": format!("Pending Acceptance by {owner}")},
                "Tags": Self::tags_for(input, "vpc-peering-connection"),
            });
            self.create(ctx, TY, &id, body.clone())?;
            if (&owner, &peer_region) != (&account, &region) {
                let at = format!("{owner}/{peer_region}");
                let target = mcle_sdk::CrudTarget {
                    id: format!("{at}/{id}"),
                    name: id.clone(),
                    parent: at,
                };
                self.generic
                    .engine()
                    .create(&ctx.sandbox, TY, &target, body.clone())?;
            }
            return Ok(self.render(ctx, TY, &json!({ "VpcPeeringConnection": body })));
        }
        let id = s("VpcPeeringConnectionId").unwrap_or_default();
        let rec = self.need(ctx, TY, &id)?;
        let mut body = rec.body.clone();
        let accepter = body["AccepterVpcInfo"]["OwnerId"] == account.as_str()
            && body["AccepterVpcInfo"]["Region"] == region.as_str();
        let status = body["Status"]["Code"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let wrong = || {
            invalid(
                "InvalidStateTransition",
                &format!("Invalid state transition of {id}, currently {status}"),
            )
        };
        let out = match op {
            "AcceptVpcPeeringConnection" | "RejectVpcPeeringConnection" => {
                if !accepter {
                    return Err(invalid(
                        "OperationNotPermitted",
                        "Only the accepter can accept or reject the peering connection",
                    ));
                }
                let accept = op.starts_with("Accept");
                if status != "pending-acceptance" && !(accept && status == "active") {
                    return Err(wrong());
                }
                body["Status"] = if accept {
                    json!({"Code": "active", "Message": "Active"})
                } else {
                    json!({"Code": "rejected", "Message": "Rejected"})
                };
                if accept {
                    json!({ "VpcPeeringConnection": body })
                } else {
                    json!({"Return": true})
                }
            }
            "DeleteVpcPeeringConnection" => {
                if matches!(status.as_str(), "rejected" | "deleted") {
                    return Err(wrong());
                }
                body["Status"] = json!({"Code": "deleted", "Message": "Deleted"});
                json!({"Return": true})
            }
            _ => {
                if status != "active" {
                    return Err(wrong());
                }
                let mut out = json!({});
                for (given, side) in [
                    ("RequesterPeeringConnectionOptions", "RequesterVpcInfo"),
                    ("AccepterPeeringConnectionOptions", "AccepterVpcInfo"),
                ] {
                    let Some(options) = b[given].as_object() else {
                        continue;
                    };
                    for (k, v) in options {
                        body[side]["PeeringOptions"][k] = json!(v == "true" || *v == true);
                    }
                    out[given] = body[side]["PeeringOptions"].clone();
                }
                out
            }
        };
        for side in ["RequesterVpcInfo", "AccepterVpcInfo"] {
            if let Some(copy) = self.peering_at(ctx, &body[side].clone(), &id) {
                self.save(ctx, copy, body.clone())?;
            }
        }
        Ok(self.render(ctx, TY, &out))
    }

    fn flow_log_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const TY: &str = "flow_log";
        let b = &input.body;
        let s = |k: &str| b[k].as_str().filter(|v| !v.is_empty());
        let bad = |m: &str| invalid("InvalidParameter", m);
        if op == "DeleteFlowLogs" {
            for id in strings(b.get("FlowLogId")) {
                let rec = self.need(ctx, TY, &id)?;
                self.generic.engine().delete(&ctx.sandbox, TY, &rec.id);
            }
            return Ok(self.render(ctx, TY, &json!({"Unsuccessful": []})));
        }
        let kind = match s("ResourceType") {
            Some("VPC") => "vpc",
            Some("Subnet") => "subnet",
            Some("NetworkInterface") => "network_interface",
            _ => return Err(bad("MCLE logs a VPC, Subnet or NetworkInterface")),
        };
        let destination = s("LogDestinationType").unwrap_or("cloud-watch-logs");
        match destination {
            "cloud-watch-logs" => {
                if (s("LogGroupName").is_none() && s("LogDestination").is_none())
                    || s("DeliverLogsPermissionArn").is_none()
                {
                    return Err(bad(
                        "CloudWatch Logs delivery needs a log group and DeliverLogsPermissionArn",
                    ));
                }
            }
            "s3" | "kinesis-data-firehose" if s("LogDestination").is_some() => {}
            _ => return Err(bad("Invalid log destination")),
        }
        let traffic = s("TrafficType").unwrap_or("ALL");
        if !matches!(traffic, "ACCEPT" | "REJECT" | "ALL") {
            return Err(bad("Invalid TrafficType"));
        }
        let ids = strings(b.get("ResourceId"));
        if ids.is_empty() {
            return Err(bad("ResourceId is required"));
        }
        for id in &ids {
            self.need(ctx, kind, id)?;
        }
        let mut made = Vec::new();
        for resource in ids {
            let id = self.id("fl");
            let mut body = json!({
                "FlowLogId": id, "ResourceId": resource, "TrafficType": traffic,
                "LogDestinationType": destination, "FlowLogStatus": "ACTIVE",
                "DeliverLogsStatus": "SUCCESS", "CreationTime": self.now(),
                "MaxAggregationInterval": number(&b["MaxAggregationInterval"]).unwrap_or(600),
                "LogFormat": s("LogFormat").unwrap_or("${version} ${account-id} ${interface-id} ${srcaddr} ${dstaddr} ${srcport} ${dstport} ${protocol} ${packets} ${bytes} ${start} ${end} ${action} ${log-status}"),
                "Tags": Self::tags_for(input, "vpc-flow-log"),
            });
            for k in ["LogGroupName", "LogDestination", "DeliverLogsPermissionArn"] {
                if let Some(v) = s(k) {
                    body[k] = json!(v);
                }
            }
            if let Some(o) = b.get("DestinationOptions") {
                body["DestinationOptions"] = o.clone();
            }
            self.create(ctx, TY, &id, body)?;
            made.push(id);
        }
        let mut out = json!({"FlowLogIds": made, "Unsuccessful": []});
        if let Some(token) = s("ClientToken") {
            out["ClientToken"] = json!(token);
        }
        Ok(self.render(ctx, TY, &out))
    }

    fn egress_gateway_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const TY: &str = "egress_only_internet_gateway";
        let b = &input.body;
        let out = if op.starts_with("Create") {
            let vpc = self.need(ctx, "vpc", b["VpcId"].as_str().unwrap_or_default())?;
            let id = self.id("eigw");
            let body = json!({
                "EgressOnlyInternetGatewayId": id,
                "Attachments": [{"VpcId": vpc.name, "State": "attached"}],
                "Tags": Self::tags_for(input, "egress-only-internet-gateway"),
            });
            self.create(ctx, TY, &id, body.clone())?;
            json!({ "EgressOnlyInternetGateway": body })
        } else {
            let rec = self.need(
                ctx,
                TY,
                b["EgressOnlyInternetGatewayId"]
                    .as_str()
                    .unwrap_or_default(),
            )?;
            self.generic.engine().delete(&ctx.sandbox, TY, &rec.id);
            json!({"ReturnCode": true})
        };
        Ok(self.render(ctx, TY, &out))
    }

    fn account(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let out = if op == "DescribeRegions" {
            let asked = strings(b.get("RegionName"));
            if let Some(unknown) = asked.iter().find(|r| !REGIONS.contains(&r.as_str())) {
                return Err(invalid(
                    "InvalidParameterValue",
                    &format!("Invalid region name: [{unknown}]"),
                ));
            }
            let f = filters(input);
            let regions: Vec<Value> = REGIONS
                .iter()
                .filter(|r| asked.is_empty() || asked.iter().any(|a| a == *r))
                .map(|r| {
                    json!({"RegionName": r, "Endpoint": format!("ec2.{r}.amazonaws.com"), "OptInStatus": "opt-in-not-required"})
                })
                .filter(|r| matches(r, &f))
                .collect();
            json!({ "Regions": regions })
        } else {
            let asked = strings(b.get("AttributeName"));
            let attributes: Vec<Value> = [
                ("supported-platforms", "VPC"),
                ("default-vpc", "none"),
                ("max-instances", "20"),
                ("max-elastic-ips", "5"),
                ("vpc-max-elastic-ips", "5"),
                ("vpc-max-security-groups-per-interface", "5"),
            ]
            .iter()
            .filter(|(n, _)| asked.is_empty() || asked.iter().any(|a| a == n))
            .map(|(n, v)| json!({"AttributeName": n, "AttributeValues": [{"AttributeValue": v}]}))
            .collect();
            json!({ "AccountAttributes": attributes })
        };
        Ok(self.render(ctx, "account_attribute", &out))
    }

    pub(crate) fn network(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        match op {
            _ if op.contains("NetworkAcl") => self.acl_op(ctx, op, input),
            _ if op.contains("DhcpOptions") => self.dhcp_op(ctx, op, input),
            _ if op.contains("VpcPeering") => self.peering_op(ctx, op, input),
            _ if op.contains("FlowLogs") => self.flow_log_op(ctx, op, input),
            _ if op.contains("EgressOnly") => self.egress_gateway_op(ctx, op, input),
            "DescribeRegions" | "DescribeAccountAttributes" => self.account(ctx, op, input),
            _ => Err(CloudError::not_implemented("ec2", op)),
        }
    }
}
