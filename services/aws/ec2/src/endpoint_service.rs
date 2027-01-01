//! VPC endpoint services: the ones AWS offers, and the caller's own PrivateLink configurations.
//! Load balancers belong to another service, so their ARNs are checked for form only.

use crate::common::{list, missing, opt, page, refuse, shown, tags, text, truthy};
use crate::{filters, invalid, matches, strings, Ec2};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

const SERVICE: &str = "vpc_endpoint_service";

/// AWS services reached through interface endpoints.
const INTERFACE: [&str; 26] = [
    "autoscaling",
    "cloudformation",
    "ec2",
    "ec2messages",
    "ecr.api",
    "ecr.dkr",
    "ecs",
    "eks",
    "elasticfilesystem",
    "elasticloadbalancing",
    "events",
    "execute-api",
    "kinesis-streams",
    "kms",
    "lambda",
    "logs",
    "monitoring",
    "rds",
    "secretsmanager",
    "sns",
    "sqs",
    "ssm",
    "ssmmessages",
    "states",
    "sts",
    "xray",
];

impl Ec2 {
    /// Every service an endpoint may name in this region, as `ServiceDetails`.
    fn offered(&self, ctx: &RequestContext) -> Vec<Value> {
        let region = Self::region(ctx);
        let zones: Vec<String> = ["a", "b", "c"]
            .iter()
            .map(|z| format!("{region}{z}"))
            .collect();
        let amazon = |short: &str, kind: &str| {
            let name = format!("com.amazonaws.{region}.{short}");
            let dns = match short.split_once('.') {
                Some((a, b)) => format!("{b}.{a}.{region}.amazonaws.com"),
                None => format!("{short}.{region}.amazonaws.com"),
            };
            let digest: u64 = name.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
            });
            json!({
                "ServiceName": name, "ServiceId": format!("vpce-svc-0{digest:016x}"),
                "ServiceType": [{"ServiceType": kind}], "Owner": "amazon", "ServiceRegion": region,
                "AvailabilityZones": zones, "BaseEndpointDnsNames": [dns],
                "VpcEndpointPolicySupported": true, "AcceptanceRequired": false,
                "ManagesVpcEndpoints": false, "SupportedIpAddressTypes": ["ipv4"], "Tags": [],
            })
        };
        let mut out: Vec<Value> = ["s3", "dynamodb"]
            .iter()
            .map(|s| amazon(s, "Gateway"))
            .collect();
        out.push(amazon("s3", "Interface"));
        out.extend(INTERFACE.iter().map(|s| amazon(s, "Interface")));
        for own in self.views(ctx, SERVICE) {
            let mut v = own.clone();
            v["Owner"] = json!(Self::parent(ctx).0);
            v["ServiceRegion"] = json!(region);
            v["VpcEndpointPolicySupported"] = json!(false);
            out.push(v);
        }
        out
    }

    fn balancers(b: &Value, key: &str, kind: &str) -> Result<Vec<String>, CloudError> {
        let arns = strings(b.get(key));
        if let Some(wrong) = arns
            .iter()
            .find(|a| !a.starts_with("arn:") || !a.contains(&format!(":loadbalancer/{kind}/")))
        {
            return Err(invalid(
                "InvalidParameter",
                &format!("{wrong} is not the ARN of a load balancer of this kind"),
            ));
        }
        Ok(arns)
    }

    pub(crate) fn endpoint_service(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let region = Self::region(ctx);
        match op {
            "CreateVpcEndpointServiceConfiguration" => {
                refuse(b, &["PrivateDnsName", "SupportedRegion"])?;
                let network = Self::balancers(b, "NetworkLoadBalancerArn", "net")?;
                let gateway = Self::balancers(b, "GatewayLoadBalancerArn", "gwy")?;
                if network.is_empty() == gateway.is_empty() {
                    return Err(invalid(
                        "InvalidParameter",
                        "Give Network Load Balancers or Gateway Load Balancers",
                    ));
                }
                let id = self.id("vpce-svc");
                let name = format!("com.amazonaws.vpce.{region}.{id}");
                let kind = if gateway.is_empty() {
                    "Interface"
                } else {
                    "GatewayLoadBalancer"
                };
                let mut addresses = strings(b.get("SupportedIpAddressType"));
                if addresses.is_empty() {
                    addresses.push("ipv4".into());
                }
                let body = json!({
                    "ServiceId": id, "ServiceName": name, "ServiceState": "Available",
                    "ServiceType": [{"ServiceType": kind}],
                    "AcceptanceRequired": b.get("AcceptanceRequired").is_none_or(truthy),
                    "AvailabilityZones": [format!("{region}a")], "ManagesVpcEndpoints": false,
                    "NetworkLoadBalancerArns": network, "GatewayLoadBalancerArns": gateway,
                    "SupportedIpAddressTypes": addresses,
                    "BaseEndpointDnsNames": [format!("{id}.{region}.vpce.amazonaws.com")],
                    "PayerResponsibility": "ServiceOwner", "Tags": tags(input, "vpc-endpoint-service"),
                    "_principals": [],
                });
                self.create(ctx, SERVICE, &id, body.clone())?;
                let mut out = json!({ "ServiceConfiguration": shown(body) });
                if let Some(token) = opt(b, "ClientToken") {
                    out["ClientToken"] = json!(token);
                }
                Ok(self.render(ctx, SERVICE, &out))
            }
            "DescribeVpcEndpointServiceConfigurations" => self.describe(
                ctx,
                input,
                SERVICE,
                "ServiceId",
                "ServiceId",
                "ServiceConfigurations",
                self.views(ctx, SERVICE),
            ),
            "ModifyVpcEndpointServiceConfiguration" => {
                refuse(
                    b,
                    &[
                        "PrivateDnsName",
                        "RemovePrivateDnsName",
                        "AddSupportedRegion",
                        "RemoveSupportedRegion",
                    ],
                )?;
                let rec = self.need(ctx, SERVICE, &text(b, "ServiceId"))?;
                let mut body = rec.body.clone();
                if let Some(v) = b.get("AcceptanceRequired") {
                    body["AcceptanceRequired"] = json!(truthy(v));
                }
                for (member, add, remove, kind) in [
                    (
                        "NetworkLoadBalancerArns",
                        "AddNetworkLoadBalancerArn",
                        "RemoveNetworkLoadBalancerArn",
                        "net",
                    ),
                    (
                        "GatewayLoadBalancerArns",
                        "AddGatewayLoadBalancerArn",
                        "RemoveGatewayLoadBalancerArn",
                        "gwy",
                    ),
                ] {
                    let mut held = strings(body.get(member));
                    let added = Self::balancers(b, add, kind)?;
                    let removed = strings(b.get(remove));
                    held.retain(|a| !removed.contains(a) && !added.contains(a));
                    held.extend(added);
                    body[member] = json!(held);
                }
                if strings(body.get("NetworkLoadBalancerArns")).is_empty()
                    == strings(body.get("GatewayLoadBalancerArns")).is_empty()
                {
                    return Err(invalid(
                        "InvalidParameter",
                        "A service keeps load balancers of one kind",
                    ));
                }
                let mut types = strings(body.get("SupportedIpAddressTypes"));
                let removed = strings(b.get("RemoveSupportedIpAddressType"));
                types.retain(|t| !removed.contains(t));
                for t in strings(b.get("AddSupportedIpAddressType")) {
                    if !types.contains(&t) {
                        types.push(t);
                    }
                }
                body["SupportedIpAddressTypes"] = json!(types);
                self.save(ctx, rec, body)?;
                Ok(self.render(ctx, SERVICE, &json!({"Return": true})))
            }
            "DeleteVpcEndpointServiceConfigurations" => {
                let ids = strings(b.get("ServiceId"));
                if ids.is_empty() {
                    return Err(missing("ServiceId"));
                }
                let endpoints = self.all(ctx, "vpc_endpoint");
                let mut failed = Vec::new();
                for id in ids {
                    let fail = |code: &str, message: &str| json!({"ResourceId": id, "Error": {"Code": code, "Message": message}});
                    let Some(rec) = self.get(ctx, SERVICE, &id) else {
                        failed.push(fail(
                            "InvalidVpcEndpointServiceId.NotFound",
                            "No such service",
                        ));
                        continue;
                    };
                    if endpoints.iter().any(|e| {
                        e.body["ServiceName"] == rec.body["ServiceName"]
                            && e.body["State"] != "deleted"
                    }) {
                        failed.push(fail(
                            "ExistingVpcEndpointConnections",
                            "The service has endpoint connections",
                        ));
                        continue;
                    }
                    self.remove(ctx, &rec, SERVICE);
                }
                Ok(self.render(ctx, SERVICE, &json!({ "Unsuccessful": failed })))
            }
            "DescribeVpcEndpointServicePermissions" => {
                let rec = self.need(ctx, SERVICE, &text(b, "ServiceId"))?;
                let f = filters(input);
                let items: Vec<Value> = list(&rec.body["_principals"])
                    .into_iter()
                    .filter(|p| matches(p, &f))
                    .collect();
                Ok(self.render(ctx, SERVICE, &page(input, "AllowedPrincipals", items)?))
            }
            "ModifyVpcEndpointServicePermissions" => {
                refuse(b, &["PermissionType"])?;
                let rec = self.need(ctx, SERVICE, &text(b, "ServiceId"))?;
                let mut held = list(&rec.body["_principals"]);
                let removed = strings(b.get("RemoveAllowedPrincipals"));
                held.retain(|p| !removed.iter().any(|r| p["Principal"] == r.as_str()));
                let mut added = Vec::new();
                for principal in strings(b.get("AddAllowedPrincipals")) {
                    if principal != "*" && !principal.starts_with("arn:") {
                        return Err(invalid(
                            "InvalidPrincipal",
                            &format!("{principal} is not an ARN"),
                        ));
                    }
                    if held.iter().any(|p| p["Principal"] == principal.as_str()) {
                        continue;
                    }
                    let kind = match principal.rsplit(':').next().unwrap_or_default() {
                        _ if principal == "*" => "All",
                        "root" => "Account",
                        r if r.starts_with("user/") => "User",
                        r if r.starts_with("role/") => "Role",
                        _ => "Service",
                    };
                    let entry = json!({
                        "PrincipalType": kind, "Principal": principal,
                        "ServicePermissionId": self.id("vpce-svc-perm"), "ServiceId": rec.name,
                    });
                    held.push(entry.clone());
                    added.push(entry);
                }
                let mut body = rec.body.clone();
                body["_principals"] = json!(held);
                self.save(ctx, rec, body)?;
                Ok(self.render(
                    ctx,
                    SERVICE,
                    &json!({"Return": true, "AddedPrincipals": added}),
                ))
            }
            _ => {
                refuse(b, &["ServiceRegion"])?;
                let names = strings(b.get("ServiceName"));
                let offered = self.offered(ctx);
                if let Some(unknown) = names
                    .iter()
                    .find(|n| !offered.iter().any(|s| s["ServiceName"] == n.as_str()))
                {
                    return Err(invalid(
                        "InvalidServiceName",
                        &format!("The Vpc Endpoint Service '{unknown}' does not exist"),
                    ));
                }
                let f = filters(input);
                let items: Vec<Value> = offered
                    .into_iter()
                    .filter(|s| {
                        names.is_empty() || names.iter().any(|n| s["ServiceName"] == n.as_str())
                    })
                    .filter(|s| {
                        let mut view = s.clone();
                        view["ServiceType"] = s["ServiceType"][0]["ServiceType"].clone();
                        matches(&view, &f)
                    })
                    .collect();
                let mut out = page(input, "ServiceDetails", items)?;
                let mut listed: Vec<Value> = list(&out["ServiceDetails"])
                    .iter()
                    .map(|s| s["ServiceName"].clone())
                    .collect();
                listed.dedup();
                out["ServiceNames"] = json!(listed);
                if let Some(o) = out["ServiceDetails"].as_array_mut() {
                    for s in o {
                        if let Some(s) = s.as_object_mut() {
                            s.remove("ServiceState");
                        }
                    }
                }
                Ok(self.render(ctx, SERVICE, &out))
            }
        }
    }
}
