//! Secondary and IPv6 CIDR blocks of VPCs and subnets, CIDR reservations, the addresses of
//! network interfaces, and the default VPC.

use crate::common::{
    address, bad, list, missing, number, opt, refuse, shown, tags, text, truthy, Cidr,
};
use crate::{invalid, strings, Ec2};
use mcle_sdk::{CloudError, CrudRecord, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

const RESERVATION: &str = "subnet_cidr_reservation";
const ENI: &str = "network_interface";
const SIX: &str = "Ipv6CidrBlockAssociationSet";

fn blocks(body: &Value, set: &str, key: &str) -> Vec<Cidr> {
    list(&body[set])
        .iter()
        .filter_map(|a| Cidr::parse(a[key].as_str()?).ok())
        .collect()
}

pub(crate) fn private_dns(ip: &str) -> String {
    format!("ip-{}.ec2.internal", ip.replace('.', "-"))
}

impl Ec2 {
    /// A `/56` from Amazon's pool for a VPC.
    fn amazon_ipv6(&self) -> String {
        let hex = self.host.ids.pick_alphabet(6, b"0123456789abcdef");
        let n = u32::from_str_radix(&hex, 16).unwrap_or(0);
        format!("2600:1f16:{:x}:{:x}::/56", n >> 8, (n & 0xff) << 8)
    }

    fn ipv6_association(&self, prefix: &str, cidr: &str, region: Option<&str>) -> Value {
        let mut a = json!({
            "AssociationId": self.id(prefix), "Ipv6CidrBlock": cidr,
            "Ipv6CidrBlockState": {"State": "associated"},
        });
        if let Some(r) = region {
            a["Ipv6Pool"] = json!("Amazon");
            a["NetworkBorderGroup"] = json!(r);
        }
        a
    }

    /// What `CreateVpc` asks for in IPv6, as the member the new record holds.
    pub(crate) fn new_vpc_ipv6(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Option<Value>, CloudError> {
        refuse(
            body,
            &[
                "Ipv6Pool",
                "Ipv6CidrBlock",
                "Ipv6IpamPoolId",
                "Ipv4IpamPoolId",
            ],
        )?;
        if !truthy(&body["AmazonProvidedIpv6CidrBlock"]) {
            return Ok(None);
        }
        let region = Self::region(ctx);
        Ok(Some(json!([self.ipv6_association(
            "vpc-cidr-assoc",
            &self.amazon_ipv6(),
            Some(&region)
        )])))
    }

    /// The association of an IPv6 block with a subnet of `vpc`, checked against its siblings.
    pub(crate) fn new_subnet_ipv6(
        &self,
        ctx: &RequestContext,
        vpc: &str,
        block: &str,
    ) -> Result<Value, CloudError> {
        let cidr = Cidr::parse(block)?;
        let vpc_body = self.need(ctx, "vpc", vpc)?.body;
        if !cidr.v6 || !(44..=64).contains(&cidr.len) || cidr.len % 4 != 0 {
            return Err(invalid(
                "InvalidSubnet.Range",
                "An IPv6 subnet block is between /44 and /64 in steps of 4",
            ));
        }
        if !blocks(&vpc_body, SIX, "Ipv6CidrBlock")
            .iter()
            .any(|v| v.contains(&cidr))
        {
            return Err(invalid(
                "InvalidSubnet.Range",
                &format!("The CIDR '{block}' is not within an IPv6 block of {vpc}"),
            ));
        }
        let taken = self.all(ctx, "subnet").iter().any(|s| {
            s.body["VpcId"] == vpc
                && blocks(&s.body, SIX, "Ipv6CidrBlock")
                    .iter()
                    .any(|o| o.overlaps(&cidr))
        });
        if taken {
            return Err(invalid(
                "InvalidSubnet.Conflict",
                &format!("The CIDR '{block}' conflicts with another subnet"),
            ));
        }
        Ok(self.ipv6_association("subnet-cidr-assoc", block, None))
    }

    fn reservations(&self, ctx: &RequestContext, subnet: &str) -> Vec<Value> {
        self.views(ctx, RESERVATION)
            .into_iter()
            .filter(|r| r["SubnetId"] == subnet)
            .collect()
    }

    fn taken_addresses(&self, ctx: &RequestContext, subnet: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for eni in self.all(ctx, ENI) {
            if eni.body["SubnetId"] != subnet {
                continue;
            }
            for a in list(&eni.body["PrivateIpAddresses"]) {
                if let Some(ip) = a["PrivateIpAddress"].as_str() {
                    out.push((ip.to_string(), eni.name.clone()));
                }
            }
            for a in list(&eni.body["Ipv6Addresses"]) {
                if let Some(ip) = a["Ipv6Address"].as_str() {
                    out.push((ip.to_string(), eni.name.clone()));
                }
            }
        }
        out
    }

    /// `count` unused addresses of a subnet, lowest first. AWS keeps the first four and the last
    /// one of an IPv4 subnet; explicit reservations are never handed out.
    pub(crate) fn free_addresses(
        &self,
        ctx: &RequestContext,
        subnet: &CrudRecord,
        v6: bool,
        count: usize,
    ) -> Result<Vec<String>, CloudError> {
        let block = if v6 {
            blocks(&subnet.body, SIX, "Ipv6CidrBlock").first().copied()
        } else {
            subnet.body["CidrBlock"]
                .as_str()
                .and_then(|c| Cidr::parse(c).ok())
        };
        let block =
            block.ok_or_else(|| bad(&format!("{} has no block of that family", subnet.name)))?;
        let reserved: Vec<Cidr> = self
            .reservations(ctx, &subnet.name)
            .iter()
            .filter(|r| r["ReservationType"] == "explicit")
            .filter_map(|r| Cidr::parse(r["Cidr"].as_str()?).ok())
            .collect();
        let taken: Vec<u128> = self
            .taken_addresses(ctx, &subnet.name)
            .iter()
            .filter_map(|(a, _)| address(a).map(|a| a.0))
            .collect();
        let end = block.size().saturating_sub(u128::from(!v6)).min(1 << 20);
        let found: Vec<String> = (4..end)
            .filter(|n| {
                let a = block.first + n;
                !taken.contains(&a) && !reserved.iter().any(|r| r.has(a))
            })
            .take(count)
            .map(|n| block.address(n))
            .collect();
        if found.len() < count {
            return Err(invalid(
                "InsufficientFreeAddressesInSubnet",
                "The subnet does not have enough free addresses",
            ));
        }
        Ok(found)
    }

    /// Keeps the instance an interface is attached to in step with it.
    fn changed_interface(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        body: Value,
    ) -> Result<(), CloudError> {
        let eni = rec.name.clone();
        let instance = body["Attachment"]["InstanceId"]
            .as_str()
            .map(str::to_string);
        self.save(ctx, rec, body)?;
        if let Some(i) = instance {
            self.mirror(ctx, &i, &eni)?;
        }
        Ok(())
    }

    fn assign(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        refuse(
            b,
            &[
                "Ipv4Prefix",
                "Ipv4PrefixCount",
                "Ipv6Prefix",
                "Ipv6PrefixCount",
            ],
        )?;
        let id = text(b, "NetworkInterfaceId");
        let rec = self.need(ctx, ENI, &id)?;
        let v6 = op.contains("Ipv6");
        let (set, key) = if v6 {
            ("Ipv6Addresses", "Ipv6Address")
        } else {
            ("PrivateIpAddresses", "PrivateIpAddress")
        };
        let mut held = list(&rec.body[set]);
        let asked = strings(b.get(if v6 {
            "Ipv6Addresses"
        } else {
            "PrivateIpAddress"
        }));
        if op.starts_with("Unassign") {
            if asked.is_empty() {
                return Err(missing(key));
            }
            for ip in &asked {
                if !held.iter().any(|a| a[key] == ip.as_str()) {
                    return Err(bad(&format!("{ip} is not assigned to {id}")));
                }
                if rec.body["PrivateIpAddress"] == ip.as_str() {
                    return Err(bad("The primary address cannot be unassigned"));
                }
            }
            held.retain(|a| !asked.iter().any(|ip| a[key] == ip.as_str()));
            let mut body = rec.body.clone();
            body[set] = json!(held);
            self.changed_interface(ctx, rec, body)?;
            let out = if v6 {
                json!({"NetworkInterfaceId": id, "UnassignedIpv6Addresses": asked})
            } else {
                json!({"Return": true})
            };
            return Ok(self.render(ctx, ENI, &out));
        }
        let count_key = if v6 {
            "Ipv6AddressCount"
        } else {
            "SecondaryPrivateIpAddressCount"
        };
        let count = match b.get(count_key) {
            Some(v) => number(v)
                .filter(|n| (1..=50).contains(n))
                .ok_or_else(|| bad(&format!("{count_key} must be between 1 and 50")))?
                as usize,
            None => 0,
        };
        if asked.is_empty() == (count == 0) {
            return Err(bad("Give either addresses or a count of addresses"));
        }
        let subnet = self.need(ctx, "subnet", &text(&rec.body, "SubnetId"))?;
        let added = if asked.is_empty() {
            self.free_addresses(ctx, &subnet, v6, count)?
        } else {
            let block = if v6 {
                blocks(&subnet.body, SIX, "Ipv6CidrBlock")
            } else {
                subnet.body["CidrBlock"]
                    .as_str()
                    .and_then(|c| Cidr::parse(c).ok())
                    .into_iter()
                    .collect()
            };
            let taken = self.taken_addresses(ctx, &subnet.name);
            let mut moved = Vec::new();
            for ip in &asked {
                if !address(ip).is_some_and(|(a, six)| six == v6 && block.iter().any(|c| c.has(a)))
                {
                    return Err(bad(&format!("{ip} is not in the subnet")));
                }
                if let Some((_, other)) = taken.iter().find(|(a, e)| a == ip && *e != id) {
                    let primary =
                        self.need(ctx, ENI, other)?.body["PrivateIpAddress"] == ip.as_str();
                    if primary || !truthy(&b["AllowReassignment"]) {
                        return Err(invalid(
                            "InvalidIPAddress.InUse",
                            &format!("{ip} is already in use"),
                        ));
                    }
                    moved.push((ip.clone(), other.clone()));
                }
            }
            for (ip, other) in moved {
                let from = self.need(ctx, ENI, &other)?;
                let mut body = from.body.clone();
                let mut left = list(&body[set]);
                left.retain(|a| a[key] != ip.as_str());
                body[set] = json!(left);
                self.changed_interface(ctx, from, body)?;
            }
            asked
        };
        for ip in &added {
            if held.iter().any(|a| a[key] == ip.as_str()) {
                continue;
            }
            held.push(if v6 {
                json!({"Ipv6Address": ip})
            } else {
                json!({"PrivateIpAddress": ip, "PrivateDnsName": private_dns(ip), "Primary": false})
            });
        }
        let mut body = rec.body.clone();
        body[set] = json!(held);
        self.changed_interface(ctx, rec, body)?;
        let out = if v6 {
            json!({"NetworkInterfaceId": id, "AssignedIpv6Addresses": added})
        } else {
            let addresses: Vec<Value> = added
                .iter()
                .map(|a| json!({"PrivateIpAddress": a}))
                .collect();
            json!({"NetworkInterfaceId": id, "AssignedPrivateIpAddresses": addresses})
        };
        Ok(self.render(ctx, ENI, &out))
    }

    fn associate_vpc_block(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        refuse(
            b,
            &[
                "Ipv6Pool",
                "Ipv6CidrBlock",
                "Ipv4IpamPoolId",
                "Ipv4NetmaskLength",
                "Ipv6IpamPoolId",
                "Ipv6NetmaskLength",
            ],
        )?;
        let id = text(b, "VpcId");
        let rec = self.need(ctx, "vpc", &id)?;
        let mut body = rec.body.clone();
        let region = Self::region(ctx);
        let amazon = truthy(&b["AmazonProvidedIpv6CidrBlock"]);
        let out = match (opt(b, "CidrBlock"), amazon) {
            (Some(block), false) => {
                let cidr = Cidr::parse(block)?;
                if cidr.v6 || !(16..=28).contains(&cidr.len) {
                    return Err(invalid(
                        "InvalidVpc.Range",
                        "An IPv4 block is between /16 and /28",
                    ));
                }
                if blocks(&body, "CidrBlockAssociationSet", "CidrBlock")
                    .iter()
                    .any(|o| o.overlaps(&cidr))
                {
                    return Err(invalid(
                        "InvalidVpc.Range",
                        &format!("The CIDR '{block}' conflicts with a block of {id}"),
                    ));
                }
                let entry = json!({
                    "AssociationId": self.id("vpc-cidr-assoc"), "CidrBlock": block,
                    "CidrBlockState": {"State": "associated"},
                });
                let mut set = list(&body["CidrBlockAssociationSet"]);
                set.push(entry.clone());
                body["CidrBlockAssociationSet"] = json!(set);
                json!({"VpcId": id, "CidrBlockAssociation": entry})
            }
            (None, true) => {
                let mut set = list(&body[SIX]);
                if set.len() >= 5 {
                    return Err(invalid(
                        "CidrBlockLimitExceeded",
                        "The VPC has its five IPv6 blocks",
                    ));
                }
                let entry =
                    self.ipv6_association("vpc-cidr-assoc", &self.amazon_ipv6(), Some(&region));
                set.push(entry.clone());
                body[SIX] = json!(set);
                json!({"VpcId": id, "Ipv6CidrBlockAssociation": entry})
            }
            _ => return Err(bad("Give one of CidrBlock and AmazonProvidedIpv6CidrBlock")),
        };
        self.save(ctx, rec, body)?;
        Ok(self.render(ctx, "vpc", &out))
    }

    fn disassociate_block(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = text(&input.body, "AssociationId");
        let of_subnet = op.contains("Subnet");
        let ty = if of_subnet { "subnet" } else { "vpc" };
        let sets: &[(&str, &str)] = &[
            ("CidrBlockAssociationSet", "CidrBlock"),
            (SIX, "Ipv6CidrBlock"),
        ];
        for rec in self.all(ctx, ty) {
            for (set, key) in sets {
                let mut entries = list(&rec.body[*set]);
                let Some(at) = entries
                    .iter()
                    .position(|a| a["AssociationId"] == id.as_str())
                else {
                    continue;
                };
                let mut entry = entries.remove(at);
                if !of_subnet && *key == "CidrBlock" && entry[*key] == rec.body["CidrBlock"] {
                    return Err(invalid(
                        "OperationNotPermitted",
                        "The primary CIDR block of a VPC cannot be disassociated",
                    ));
                }
                let block = entry[*key].as_str().and_then(|c| Cidr::parse(c).ok());
                let within = |c: &Cidr| block.is_some_and(|b| b.contains(c));
                let used = if of_subnet {
                    self.taken_addresses(ctx, &rec.name)
                        .iter()
                        .filter_map(|(a, _)| address(a))
                        .any(|(a, v6)| v6 && block.is_some_and(|b| b.has(a)))
                } else {
                    self.all(ctx, "subnet").iter().any(|s| {
                        s.body["VpcId"] == rec.name.as_str()
                            && (s.body["CidrBlock"]
                                .as_str()
                                .and_then(|c| Cidr::parse(c).ok())
                                .is_some_and(|c| within(&c))
                                || blocks(&s.body, SIX, "Ipv6CidrBlock").iter().any(within))
                    })
                };
                if used {
                    return Err(invalid(
                        "InvalidCidrBlock.InUse",
                        "The CIDR block is still used by subnets or interfaces",
                    ));
                }
                let mut body = rec.body.clone();
                body[*set] = json!(entries);
                let owner = rec.name.clone();
                self.save(ctx, rec, body)?;
                let state = if *key == "CidrBlock" {
                    "CidrBlockState"
                } else {
                    "Ipv6CidrBlockState"
                };
                entry[state] = json!({"State": "disassociating"});
                let member = if *key == "CidrBlock" {
                    "CidrBlockAssociation"
                } else {
                    "Ipv6CidrBlockAssociation"
                };
                let owner_key = if of_subnet { "SubnetId" } else { "VpcId" };
                return Ok(self.render(ctx, ty, &json!({ owner_key: owner, member: entry })));
            }
        }
        Err(invalid(
            if of_subnet {
                "InvalidSubnetCidrBlockAssociationID.NotFound"
            } else {
                "InvalidVpcCidrBlockAssociationID.NotFound"
            },
            &format!("The association '{id}' does not exist"),
        ))
    }

    fn reservation(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        if op == "DeleteSubnetCidrReservation" {
            let id = text(b, "SubnetCidrReservationId");
            let rec = self.need(ctx, RESERVATION, &id)?;
            self.remove(ctx, &rec, RESERVATION);
            return Ok(self.render(
                ctx,
                RESERVATION,
                &json!({ "DeletedSubnetCidrReservation": shown(rec.body) }),
            ));
        }
        let subnet_id = text(b, "SubnetId");
        let subnet = self.need(ctx, "subnet", &subnet_id)?;
        if op == "GetSubnetCidrReservations" {
            let f = crate::filters(input);
            let all: Vec<Value> = self
                .reservations(ctx, &subnet_id)
                .into_iter()
                .filter(|r| crate::matches(r, &f))
                .collect();
            let (v6, v4): (Vec<Value>, Vec<Value>) = all
                .into_iter()
                .partition(|r| r["Cidr"].as_str().is_some_and(|c| c.contains(':')));
            return Ok(self.render(
                ctx,
                RESERVATION,
                &json!({"SubnetIpv4CidrReservations": v4, "SubnetIpv6CidrReservations": v6}),
            ));
        }
        let cidr = Cidr::parse(&text(b, "Cidr"))?;
        let kind = text(b, "ReservationType");
        if !matches!(kind.as_str(), "prefix" | "explicit") {
            return Err(bad("ReservationType must be prefix or explicit"));
        }
        let inside = if cidr.v6 {
            blocks(&subnet.body, SIX, "Ipv6CidrBlock")
        } else {
            subnet.body["CidrBlock"]
                .as_str()
                .and_then(|c| Cidr::parse(c).ok())
                .into_iter()
                .collect()
        };
        if !inside.iter().any(|s| s.contains(&cidr)) {
            return Err(bad("The reservation is not within the subnet"));
        }
        if self
            .reservations(ctx, &subnet_id)
            .iter()
            .filter_map(|r| Cidr::parse(r["Cidr"].as_str()?).ok())
            .any(|c| c.overlaps(&cidr))
        {
            return Err(bad("The reservation overlaps another reservation"));
        }
        let id = self.id("scr");
        let body = json!({
            "SubnetCidrReservationId": id, "SubnetId": subnet_id, "Cidr": text(b, "Cidr"),
            "ReservationType": kind, "OwnerId": Self::parent(ctx).0,
            "Description": b["Description"].as_str().unwrap_or_default(),
            "Tags": tags(input, "subnet-cidr-reservation"),
        });
        self.create(ctx, RESERVATION, &id, body.clone())?;
        Ok(self.render(ctx, RESERVATION, &json!({ "SubnetCidrReservation": body })))
    }

    /// A record as `Create*` leaves it: the resource's defaults with `members` over them.
    fn with_defaults(ty: &str, members: Value) -> Value {
        let mut body: Value = crate::resource(ty)
            .and_then(|r| r.hint("defaults"))
            .and_then(|d| serde_json::from_str(d).ok())
            .unwrap_or(json!({}));
        for (k, v) in members.as_object().into_iter().flatten() {
            body[k] = v.clone();
        }
        body
    }

    fn default_vpc(&self, ctx: &RequestContext) -> Option<CrudRecord> {
        self.all(ctx, "vpc")
            .into_iter()
            .find(|v| v.body["IsDefault"] == true)
    }

    fn default_subnet(
        &self,
        ctx: &RequestContext,
        vpc: &str,
        az: &str,
        block: &str,
    ) -> Result<Value, CloudError> {
        let (account, _) = Self::parent(ctx);
        let region = Self::region(ctx);
        let short: String = region.split('-').filter_map(|p| p.chars().next()).collect();
        let number = region.rsplit('-').next().unwrap_or("1");
        let zone = az.bytes().last().map_or(1, |c| c.saturating_sub(b'a') + 1);
        let id = self.id("subnet");
        let body = Self::with_defaults(
            "subnet",
            json!({
                "SubnetId": id, "VpcId": vpc, "CidrBlock": block, "AvailabilityZone": az,
                "AvailabilityZoneId": format!("{short}{number}-az{zone}"),
                "AvailableIpAddressCount": 4091, "DefaultForAz": true, "MapPublicIpOnLaunch": true,
                "OwnerId": account,
                "SubnetArn": format!("arn:aws:ec2:{region}:{account}:subnet/{id}"),
            }),
        );
        self.create(ctx, "subnet", &id, body.clone())?;
        Ok(body)
    }

    fn create_default_vpc(&self, ctx: &RequestContext) -> Result<OpOutput, CloudError> {
        if self.default_vpc(ctx).is_some() {
            return Err(invalid(
                "DefaultVpcAlreadyExists",
                "A Default VPC already exists for this region",
            ));
        }
        let (account, _) = Self::parent(ctx);
        let region = Self::region(ctx);
        let id = self.id("vpc");
        let body = Self::with_defaults(
            "vpc",
            json!({
                "VpcId": id, "CidrBlock": "172.31.0.0/16", "IsDefault": true, "OwnerId": account,
                "EnableDnsHostnames": {"Value": true},
            }),
        );
        self.create(ctx, "vpc", &id, body)?;
        self.vpc_defaults(ctx)?;
        for (n, zone) in ["a", "b", "c"].iter().enumerate() {
            let block = format!("172.31.{}.0/20", n * 16);
            self.default_subnet(ctx, &id, &format!("{region}{zone}"), &block)?;
        }
        let igw = self.id("igw");
        let gateway = Self::with_defaults(
            "internet_gateway",
            json!({"InternetGatewayId": igw, "OwnerId": account,
                "Attachments": [{"VpcId": id, "State": "available"}]}),
        );
        self.create(ctx, "internet_gateway", &igw, gateway)?;
        for table in self.all(ctx, "route_table") {
            if table.body["VpcId"] == id.as_str() {
                let mut body = table.body.clone();
                let mut routes = list(&body["Routes"]);
                routes.push(
                    json!({"DestinationCidrBlock": "0.0.0.0/0", "GatewayId": igw,
                    "State": "active", "Origin": "CreateRoute"}),
                );
                body["Routes"] = json!(routes);
                self.save(ctx, table, body)?;
            }
        }
        let vpc = self.need(ctx, "vpc", &id)?.body;
        Ok(self.render(ctx, "vpc", &json!({ "Vpc": shown(vpc) })))
    }

    pub(crate) fn addressing(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        match op {
            "AssociateVpcCidrBlock" => self.associate_vpc_block(ctx, input),
            "AssociateSubnetCidrBlock" => {
                refuse(b, &["Ipv6IpamPoolId", "Ipv6NetmaskLength"])?;
                let id = text(b, "SubnetId");
                let rec = self.need(ctx, "subnet", &id)?;
                if !list(&rec.body[SIX]).is_empty() {
                    return Err(invalid(
                        "InvalidSubnet.Conflict",
                        "A subnet holds one IPv6 block",
                    ));
                }
                let vpc = text(&rec.body, "VpcId");
                let entry = self.new_subnet_ipv6(ctx, &vpc, &text(b, "Ipv6CidrBlock"))?;
                let mut body = rec.body.clone();
                body[SIX] = json!([entry]);
                self.save(ctx, rec, body)?;
                Ok(self.render(
                    ctx,
                    "subnet",
                    &json!({"SubnetId": id, "Ipv6CidrBlockAssociation": entry}),
                ))
            }
            "DisassociateVpcCidrBlock" | "DisassociateSubnetCidrBlock" => {
                self.disassociate_block(ctx, op, input)
            }
            "CreateSubnetCidrReservation"
            | "GetSubnetCidrReservations"
            | "DeleteSubnetCidrReservation" => self.reservation(ctx, op, input),
            "ModifyVpcTenancy" => {
                if text(b, "InstanceTenancy") != "default" {
                    return Err(bad("The tenancy of a VPC can only be changed to default"));
                }
                let rec = self.need(ctx, "vpc", &text(b, "VpcId"))?;
                let mut body = rec.body.clone();
                body["InstanceTenancy"] = json!("default");
                self.save(ctx, rec, body)?;
                Ok(self.render(ctx, "vpc", &json!({"Return": true})))
            }
            "CreateDefaultVpc" => self.create_default_vpc(ctx),
            "CreateDefaultSubnet" => {
                refuse(b, &["Ipv6Native"])?;
                let vpc = self
                    .default_vpc(ctx)
                    .ok_or_else(|| invalid("DefaultVpcDoesNotExist", "There is no default VPC"))?;
                let region = Self::region(ctx);
                let short: String = region.split('-').filter_map(|p| p.chars().next()).collect();
                let az = match (opt(b, "AvailabilityZone"), opt(b, "AvailabilityZoneId")) {
                    (Some(a), None) => a.to_string(),
                    (None, Some(z)) => {
                        let n: u8 = z
                            .strip_prefix(&short)
                            .and_then(|z| z.rsplit("-az").next())
                            .and_then(|n| n.parse().ok())
                            .filter(|n| (1..=6).contains(n))
                            .ok_or_else(|| bad("Unknown AvailabilityZoneId"))?;
                        format!("{region}{}", char::from(b'a' + n - 1))
                    }
                    _ => return Err(bad("Give one of AvailabilityZone and AvailabilityZoneId")),
                };
                let subnets: Vec<CrudRecord> = self
                    .all(ctx, "subnet")
                    .into_iter()
                    .filter(|s| s.body["VpcId"] == vpc.name.as_str())
                    .collect();
                if subnets.iter().any(|s| {
                    s.body["DefaultForAz"] == true && s.body["AvailabilityZone"] == az.as_str()
                }) {
                    return Err(invalid(
                        "DefaultSubnetAlreadyExistsInAvailabilityZone",
                        &format!("A default subnet already exists in {az}"),
                    ));
                }
                let used: Vec<Cidr> = subnets
                    .iter()
                    .filter_map(|s| Cidr::parse(s.body["CidrBlock"].as_str()?).ok())
                    .collect();
                let block = (0..16)
                    .map(|n| format!("172.31.{}.0/20", n * 16))
                    .find(|c| Cidr::parse(c).is_ok_and(|c| !used.iter().any(|u| u.overlaps(&c))))
                    .ok_or_else(|| bad("The default VPC has no free /20 block"))?;
                let subnet = self.default_subnet(ctx, &vpc.name, &az, &block)?;
                Ok(self.render(ctx, "subnet", &json!({ "Subnet": subnet })))
            }
            _ => self.assign(ctx, op, input),
        }
    }
}
