use super::{filters, invalid, strings, Ec2};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

const TY: &str = "vpc_endpoint";
const DEFAULT_POLICY: &str = r#"{"Version":"2008-10-17","Statement":[{"Effect":"Allow","Principal":"*","Action":"*","Resource":"*"}]}"#;
/// Services reached through gateway endpoints, which have AWS-managed prefix lists.
pub(crate) const GATEWAY_SERVICES: [(&str, &str); 2] =
    [("s3", "pl-63a5400a"), ("dynamodb", "pl-02cd2c6b")];

fn yes(v: Option<&Value>) -> Option<bool> {
    match v? {
        Value::String(s) => Some(s == "true"),
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

fn edit(list: &mut Vec<String>, add: Vec<String>, remove: &[String]) {
    list.retain(|x| !remove.contains(x));
    for a in add {
        if !list.contains(&a) {
            list.push(a);
        }
    }
}

impl Ec2 {
    fn groups_json(&self, ctx: &RequestContext, ids: &[String]) -> Vec<Value> {
        ids.iter()
            .map(|g| {
                let name = self
                    .get(ctx, "security_group", g)
                    .map(|r| r.body["GroupName"].clone())
                    .unwrap_or(json!(""));
                json!({"GroupId": g, "GroupName": name})
            })
            .collect()
    }

    fn interface_details(&self, ctx: &RequestContext, body: &mut Value) {
        let region = Self::parent(ctx)
            .1
            .rsplit('/')
            .next()
            .unwrap_or("us-east-1")
            .to_string();
        let subnets = strings(body.get("SubnetIds"));
        let (account, _) = Self::parent(ctx);
        let endpoint = body["VpcEndpointId"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let mut current: Vec<(String, String)> = strings(body.get("NetworkInterfaceIds"))
            .into_iter()
            .filter_map(|e| {
                let subnet = self.get(ctx, "network_interface", &e)?.body["SubnetId"]
                    .as_str()?
                    .to_string();
                Some((e, subnet))
            })
            .collect();
        for (eni, subnet) in &current {
            if !subnets.contains(subnet) {
                if let Some(r) = self.get(ctx, "network_interface", eni) {
                    self.generic
                        .engine()
                        .delete(&ctx.sandbox, "network_interface", &r.id);
                }
            }
        }
        current.retain(|(_, s)| subnets.contains(s));
        let mut enis = Vec::new();
        for (n, subnet) in subnets.iter().enumerate() {
            if let Some((eni, _)) = current.iter().find(|(_, s)| s == subnet) {
                enis.push(eni.clone());
                continue;
            }
            let eni = self.id("eni");
            let az = self
                .get(ctx, "subnet", subnet)
                .map(|r| r.body["AvailabilityZone"].clone())
                .unwrap_or(json!(format!("{region}a")));
            let ip = format!(
                "10.0.{}.{}",
                200 + n,
                10 + self
                    .host
                    .ids
                    .pick_alphabet(2, b"0123456789")
                    .parse::<u32>()
                    .unwrap_or(0)
            );
            self.create(ctx, "network_interface", &eni, json!({
                "NetworkInterfaceId": eni, "SubnetId": subnet, "VpcId": body["VpcId"], "AvailabilityZone": az,
                "PrivateIpAddress": ip, "PrivateIpAddresses": [{"PrivateIpAddress": ip, "Primary": true}],
                "Description": format!("VPC Endpoint Interface {endpoint}"), "InterfaceType": "vpc_endpoint",
                "RequesterManaged": true, "RequesterId": "727180483921", "Status": "in-use", "OwnerId": account,
                "Groups": body["Groups"], "SourceDestCheck": true, "Ipv6Addresses": [], "Tags": [],
            }))
            .ok();
            enis.push(eni);
        }
        body["NetworkInterfaceIds"] = json!(enis);
        let id = body["VpcEndpointId"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let service = body["ServiceName"]
            .as_str()
            .unwrap_or_default()
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_string();
        let suffix = self.host.ids.alnum(8).to_ascii_lowercase();
        let base = format!("{id}-{suffix}.{service}.{region}.vpce.amazonaws.com");
        let mut dns = vec![json!({"DnsName": base, "HostedZoneId": "Z7HUB22UULQXV"})];
        if body["PrivateDnsEnabled"] == true {
            dns.push(json!({"DnsName": format!("{service}.{region}.amazonaws.com"), "HostedZoneId": "ZONEIDPENDING"}));
        }
        body["DnsEntries"] = json!(dns);
    }

    pub(crate) fn vpc_endpoint(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let (account, parent) = Self::parent(ctx);
        let region = parent.rsplit('/').next().unwrap_or("us-east-1").to_string();
        match op {
            "CreateVpcEndpoint" => {
                let vpc = b["VpcId"].as_str().unwrap_or_default();
                self.need(ctx, "vpc", vpc)?;
                let kind = b
                    .get("VpcEndpointType")
                    .and_then(Value::as_str)
                    .unwrap_or("Gateway");
                let id = self.id("vpce");
                let now = self
                    .host
                    .clock
                    .now()
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap_or_default();
                let groups = strings(b.get("SecurityGroupId"));
                let interface = kind == "Interface";
                let tags = Self::tags_of(input);
                let mut body = json!({
                    "VpcEndpointId": id,
                    "VpcEndpointType": kind,
                    "VpcId": vpc,
                    "ServiceName": b["ServiceName"],
                    "State": "available",
                    "PolicyDocument": b.get("PolicyDocument").cloned().unwrap_or(json!(DEFAULT_POLICY)),
                    "RouteTableIds": strings(b.get("RouteTableId")),
                    "SubnetIds": strings(b.get("SubnetId")),
                    "Groups": if interface { json!(self.groups_json(ctx, &groups)) } else { json!([]) },
                    "IpAddressType": b.get("IpAddressType").cloned().unwrap_or(json!("ipv4")),
                    "PrivateDnsEnabled": interface && yes(b.get("PrivateDnsEnabled")).unwrap_or(true),
                    "RequesterManaged": false,
                    "NetworkInterfaceIds": [],
                    "DnsEntries": [],
                    "CreationTimestamp": now,
                    "OwnerId": account,
                    "Tags": tags,
                });
                if interface {
                    body["DnsOptions"] = json!({"DnsRecordIpType": "ipv4", "PrivateDnsOnlyForInboundResolverEndpoint": false});
                    self.interface_details(ctx, &mut body);
                }
                self.create(ctx, TY, &id, body.clone())?;
                Ok(self.render(ctx, TY, &json!({ "VpcEndpoint": body })))
            }
            "ModifyVpcEndpoint" => {
                let id = b["VpcEndpointId"].as_str().unwrap_or_default();
                let rec = self.need(ctx, TY, id)?;
                let mut body = rec.body.clone();
                for (field, add, remove) in [
                    ("RouteTableIds", "AddRouteTableId", "RemoveRouteTableId"),
                    ("SubnetIds", "AddSubnetId", "RemoveSubnetId"),
                ] {
                    let mut list = strings(body.get(field));
                    edit(&mut list, strings(b.get(add)), &strings(b.get(remove)));
                    body[field] = json!(list);
                }
                if body["VpcEndpointType"] == "Interface" {
                    let mut groups: Vec<String> = body["Groups"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|g| g["GroupId"].as_str().map(str::to_string))
                        .collect();
                    edit(
                        &mut groups,
                        strings(b.get("AddSecurityGroupId")),
                        &strings(b.get("RemoveSecurityGroupId")),
                    );
                    body["Groups"] = json!(self.groups_json(ctx, &groups));
                    if let Some(p) = yes(b.get("PrivateDnsEnabled")) {
                        body["PrivateDnsEnabled"] = json!(p);
                    }
                    self.interface_details(ctx, &mut body);
                }
                if yes(b.get("ResetPolicy")) == Some(true) {
                    body["PolicyDocument"] = json!(DEFAULT_POLICY);
                } else if let Some(p) = b.get("PolicyDocument").filter(|p| !p.is_null()) {
                    body["PolicyDocument"] = p.clone();
                }
                self.save(ctx, rec, body)?;
                Ok(self.render(ctx, TY, &json!({ "Return": true })))
            }
            "DeleteVpcEndpoints" => {
                let mut failed = Vec::new();
                for id in strings(b.get("VpcEndpointId")) {
                    match self.get(ctx, TY, &id) {
                        Some(r) => {
                            for eni in strings(r.body.get("NetworkInterfaceIds")) {
                                if let Some(e) = self.get(ctx, "network_interface", &eni) {
                                    self.generic.engine().delete(&ctx.sandbox, "network_interface", &e.id);
                                }
                            }
                            self.generic.engine().delete(&ctx.sandbox, TY, &r.id);
                        }
                        None => failed.push(json!({
                            "ResourceId": id,
                            "Error": {"Code": "InvalidVpcEndpoint.NotFound", "Message": format!("The Vpc Endpoint Id '{id}' does not exist")},
                        })),
                    }
                }
                Ok(self.render(ctx, TY, &json!({ "Unsuccessful": failed })))
            }
            "DescribePrefixLists" => {
                let ids = strings(b.get("PrefixListId"));
                let f = filters(input);
                let lists: Vec<Value> = GATEWAY_SERVICES
                    .iter()
                    .map(|(svc, id)| {
                        let name = format!("com.amazonaws.{region}.{svc}");
                        json!({"PrefixListId": id, "PrefixListName": name, "Cidrs": ["52.216.0.0/15", "3.5.0.0/19"]})
                    })
                    .filter(|p| ids.is_empty() || ids.iter().any(|i| p["PrefixListId"] == i.as_str()))
                    .filter(|p| {
                        f.iter().all(|(name, values)| match name.as_str() {
                            "prefix-list-name" => values.iter().any(|v| p["PrefixListName"] == v.as_str()),
                            "prefix-list-id" => values.iter().any(|v| p["PrefixListId"] == v.as_str()),
                            _ => true,
                        })
                    })
                    .collect();
                Ok(self.render(ctx, TY, &json!({ "PrefixLists": lists })))
            }
            _ => Err(invalid("InvalidAction", op)),
        }
    }
}
