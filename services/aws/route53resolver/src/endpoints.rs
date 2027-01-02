//! Inbound and outbound endpoints and their IP addresses.

use crate::{error, invalid, listing, location, name_of, tags_of, text, Record, Resolver};
use mcle_cloud_aws::targets::{self, As, Call};
use mcle_sdk::{Body, CloudError, RequestContext, ResourceId};
use serde_json::{json, Value};
use std::net::{Ipv4Addr, Ipv6Addr};

const MAX_IPS: usize = 20;

/// The first value under a member called `name`, wherever it is.
fn find<'a>(v: &'a Value, name: &str) -> Option<&'a str> {
    match v {
        Value::Object(o) => o
            .get(name)
            .and_then(Value::as_str)
            .or_else(|| o.values().find_map(|v| find(v, name))),
        Value::Array(a) => a.iter().find_map(|v| find(v, name)),
        _ => None,
    }
}

impl Resolver {
    /// The VPC and IPv4 block of a subnet, from EC2.
    async fn subnet(
        &self,
        ctx: &RequestContext,
        subnet: &str,
    ) -> Result<(String, String), CloudError> {
        let who = As {
            sandbox: &ctx.sandbox,
            principal: ctx.principal.clone(),
            origin: ResourceId::Arn {
                partition: "aws".into(),
                service: "route53resolver".into(),
                region: String::new(),
                account: String::new(),
                resource: "*".into(),
            },
            depth: 1,
        };
        let call = Call::new("ec2", "DescribeSubnets", json!({ "SubnetId": [subnet] }));
        let out = targets::invoke(&self.host, who, &Self::arn(ctx, "*"), call).await;
        let body = match out.as_ref().map(|o| &o.body) {
            Ok(Body::Json(v)) => v.clone(),
            Ok(Body::Text { data, .. }) => {
                mcle_cloud_aws::xml::parse(data.as_bytes()).unwrap_or(Value::Null)
            }
            _ => Value::Null,
        };
        match (find(&body, "vpcId"), find(&body, "cidrBlock")) {
            (Some(vpc), Some(cidr)) => Ok((vpc.to_string(), cidr.to_string())),
            _ => Err(invalid(format!("the subnet {subnet} does not exist"))),
        }
    }

    /// An address request as the endpoint keeps it, with its subnet's VPC.
    async fn address(
        &self,
        ctx: &RequestContext,
        a: &Value,
        taken: &[Value],
    ) -> Result<(String, Value), CloudError> {
        let subnet = text(&a["SubnetId"]);
        let (vpc, cidr) = self.subnet(ctx, subnet).await?;
        let (network, bits) = cidr.split_once('/').unwrap_or((&cidr, "32"));
        let network = network.parse::<Ipv4Addr>().map(u32::from).unwrap_or(0);
        let size = 1u64 << (32 - bits.parse::<u32>().unwrap_or(32).min(32));
        let used = |ip: &str| taken.iter().any(|t| t["Ip"] == ip);
        let ip = match a["Ip"].as_str() {
            Some(ip) => {
                let parsed = ip
                    .parse::<Ipv4Addr>()
                    .map_err(|_| invalid(format!("{ip} is not an IPv4 address")))?;
                let offset = u32::from(parsed).wrapping_sub(network);
                if u64::from(offset) >= size || used(ip) {
                    return Err(invalid(format!("{ip} is not available in {subnet}")));
                }
                ip.to_string()
            }
            // The first four addresses of a subnet and the last are reserved.
            None => (4..size.saturating_sub(1))
                .map(|n| Ipv4Addr::from(network.wrapping_add(n as u32)).to_string())
                .find(|ip| !used(ip))
                .ok_or_else(|| invalid(format!("{subnet} has no free address")))?,
        };
        let now = self.now();
        let mut out = json!({
            "IpId": self.id("rni"), "SubnetId": subnet, "Ip": ip, "Status": "ATTACHED",
            "StatusMessage": "This IP address is operational.",
            "CreationTime": now, "ModificationTime": now,
        });
        if let Some(v6) = a["Ipv6"].as_str() {
            v6.parse::<Ipv6Addr>()
                .map_err(|_| invalid(format!("{v6} is not an IPv6 address")))?;
            out["Ipv6"] = json!(v6);
        }
        Ok((vpc, out))
    }

    pub(crate) async fn create_endpoint(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let direction = text(&b["Direction"]);
        if !["INBOUND", "OUTBOUND", "INBOUND_DELEGATION"].contains(&direction) {
            return Err(invalid(
                "Direction is INBOUND, OUTBOUND or INBOUND_DELEGATION",
            ));
        }
        if !b["OutpostArn"].is_null() || b["Dns64Enabled"] == true {
            return Err(invalid("MCLE supports neither Outpost resolvers nor DNS64"));
        }
        let groups = b["SecurityGroupIds"]
            .as_array()
            .filter(|g| !g.is_empty())
            .ok_or_else(|| invalid("SecurityGroupIds is required"))?;
        let requested = b["IpAddresses"]
            .as_array()
            .filter(|a| (2..=MAX_IPS).contains(&a.len()))
            .ok_or_else(|| invalid(format!("IpAddresses takes 2 to {MAX_IPS} addresses")))?;
        let name = name_of(&b["Name"])?;
        let tags = tags_of(&b["Tags"])?;
        let _guard = self.lock.lock().await;
        let request = self.first_use(ctx, "endpoint", b)?;
        let mut addresses: Vec<Value> = Vec::new();
        let mut host_vpc = String::new();
        for a in requested {
            let (vpc, address) = self.address(ctx, a, &addresses).await?;
            if !host_vpc.is_empty() && vpc != host_vpc {
                return Err(invalid("all subnets must be in the same VPC"));
            }
            host_vpc = vpc;
            addresses.push(address);
        }
        let prefix = match direction {
            "OUTBOUND" => "rslvr-out",
            _ => "rslvr-in",
        };
        let id = self.id(prefix);
        let now = self.now();
        let mut view = json!({
            "Id": id, "Arn": Self::arn(ctx, &format!("resolver-endpoint/{id}")),
            "CreatorRequestId": request, "Direction": direction, "SecurityGroupIds": groups,
            "IpAddressCount": addresses.len(), "HostVPCId": host_vpc,
            "Status": "OPERATIONAL",
            "StatusMessage": "This Resolver Endpoint is operational.",
            "ResolverEndpointType": b["ResolverEndpointType"].as_str().unwrap_or("IPV4"),
            "Protocols": match &b["Protocols"] { Value::Null => json!(["Do53"]), p => p.clone() },
            "RniEnhancedMetricsEnabled": b["RniEnhancedMetricsEnabled"] == true,
            "TargetNameServerMetricsEnabled": b["TargetNameServerMetricsEnabled"] == true,
            "CreationTime": now, "ModificationTime": now,
        });
        if let Some(n) = name {
            view["Name"] = json!(n);
        }
        let record = Record {
            view,
            tags,
            extra: Value::Array(addresses),
        };
        self.put(ctx, "endpoint", &id, &record)?;
        Ok(json!({ "ResolverEndpoint": record.view }))
    }

    fn endpoint(&self, ctx: &RequestContext, b: &Value) -> Result<Record, CloudError> {
        self.need(
            ctx,
            "endpoint",
            "Resolver endpoint",
            &b["ResolverEndpointId"],
        )
    }

    fn save_endpoint(&self, ctx: &RequestContext, r: &mut Record) -> Result<Value, CloudError> {
        r.view["IpAddressCount"] = json!(r.extra.as_array().map_or(0, Vec::len));
        r.view["ModificationTime"] = json!(self.now());
        let id = text(&r.view["Id"]).to_string();
        self.put(ctx, "endpoint", &id, r)?;
        Ok(json!({ "ResolverEndpoint": r.view }))
    }

    pub(crate) async fn add_ip(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().await;
        let mut r = self.endpoint(ctx, b)?;
        let mut addresses = r.extra.as_array().cloned().unwrap_or_default();
        if addresses.len() >= MAX_IPS {
            return Err(error(
                "LimitExceededException",
                format!("at most {MAX_IPS} IP addresses"),
            ));
        }
        let (vpc, address) = self.address(ctx, &b["IpAddress"], &addresses).await?;
        if r.view["HostVPCId"] != vpc {
            return Err(invalid("the subnet is not in the endpoint's VPC"));
        }
        addresses.push(address);
        r.extra = Value::Array(addresses);
        self.save_endpoint(ctx, &mut r)
    }

    pub(crate) fn endpoint_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Option<Result<Value, CloudError>> {
        Some(match op {
            "GetResolverEndpoint" => self
                .endpoint(ctx, b)
                .map(|r| json!({ "ResolverEndpoint": r.view })),
            "ListResolverEndpoints" => listing(b, "ResolverEndpoints", self.views(ctx, "endpoint")),
            "ListResolverEndpointIpAddresses" => self.list_ips(ctx, b),
            "UpdateResolverEndpoint" => self.update_endpoint(ctx, b),
            "DisassociateResolverEndpointIpAddress" => self.remove_ip(ctx, b),
            "DeleteResolverEndpoint" => self.delete_endpoint(ctx, b),
            _ => return None,
        })
    }

    fn list_ips(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let r = self.endpoint(ctx, b)?;
        let items = r
            .extra
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| (text(&a["IpId"]).to_string(), a.clone()))
            .collect::<std::collections::BTreeMap<_, _>>();
        listing(b, "IpAddresses", items.into_iter().collect())
    }

    fn update_endpoint(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut r = self.endpoint(ctx, b)?;
        if b["Dns64Enabled"] == true || !b["UpdateIpAddresses"].is_null() {
            return Err(invalid(
                "MCLE cannot change addresses to IPv6 or enable DNS64",
            ));
        }
        if let Some(n) = name_of(&b["Name"])? {
            r.view["Name"] = json!(n);
        }
        for member in [
            "ResolverEndpointType",
            "Protocols",
            "RniEnhancedMetricsEnabled",
            "TargetNameServerMetricsEnabled",
        ] {
            if !b[member].is_null() {
                r.view[member] = b[member].clone();
            }
        }
        self.save_endpoint(ctx, &mut r)
    }

    fn remove_ip(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut r = self.endpoint(ctx, b)?;
        let a = &b["IpAddress"];
        let mut addresses = r.extra.as_array().cloned().unwrap_or_default();
        let at = addresses
            .iter()
            .position(|x| match a["IpId"].is_null() {
                false => x["IpId"] == a["IpId"],
                true => x["SubnetId"] == a["SubnetId"] && x["Ip"] == a["Ip"],
            })
            .ok_or_else(|| crate::missing("IP address", text(&a["IpId"])))?;
        if addresses.len() <= 2 {
            return Err(error(
                "InvalidRequestException",
                "an endpoint keeps at least two IP addresses",
            ));
        }
        addresses.remove(at);
        r.extra = Value::Array(addresses);
        self.save_endpoint(ctx, &mut r)
    }

    fn delete_endpoint(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let r = self.endpoint(ctx, b)?;
        let id = text(&r.view["Id"]);
        if self
            .all(ctx, "rule")
            .iter()
            .any(|(_, rule)| rule.view["ResolverEndpointId"] == id)
        {
            return Err(error(
                "InvalidRequestException",
                format!(
                    "the endpoint {id} of account {} is used by resolver rules",
                    location(ctx).0
                ),
            ));
        }
        self.delete(ctx, "endpoint", id);
        let mut view = r.view.clone();
        view["Status"] = json!("DELETING");
        Ok(json!({ "ResolverEndpoint": view }))
    }
}
