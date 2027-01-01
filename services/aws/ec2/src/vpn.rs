//! Virtual private gateways, customer gateways and Site-to-Site VPN connections. No tunnel is
//! ever up: both report `DOWN`.

use crate::common::{bad, list, missing, number, opt, refuse, shown, tags, text, truthy, Cidr};
use crate::{invalid, Ec2};
use mcle_sdk::{CloudError, CrudRecord, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};
use std::net::Ipv4Addr;

pub(crate) const VGW: &str = "vpn_gateway";
pub(crate) const CGW: &str = "customer_gateway";
pub(crate) const VPN: &str = "vpn_connection";

fn state_error(message: String) -> CloudError {
    invalid("IncorrectState", &message)
}

fn attached_to(gateway: &Value, vpc: &str) -> bool {
    list(&gateway["VpcAttachments"])
        .iter()
        .any(|a| a["VpcId"] == vpc && a["State"] == "attached")
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The device configuration AWS returns with a connection, cut down to the members tools read.
fn configuration(id: &str, cgw: &Value, side_asn: &Value, tunnels: &[Value]) -> String {
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<vpn_connection id=\"{id}\">\n  <customer_gateway_id>{}</customer_gateway_id>\n",
        cgw["CustomerGatewayId"].as_str().unwrap_or_default()
    );
    for t in tunnels {
        let s = |k: &str| xml(t[k].as_str().unwrap_or_default());
        let (inside, hosts) = match Cidr::parse(t["TunnelInsideCidr"].as_str().unwrap_or_default())
        {
            Ok(c) => (c, true),
            Err(_) => (
                Cidr {
                    first: 0,
                    len: 30,
                    v6: false,
                },
                false,
            ),
        };
        let host = |n| {
            if hosts {
                inside.address(n)
            } else {
                String::new()
            }
        };
        out.push_str(&format!(
            "  <ipsec_tunnel>\n    <customer_gateway>\n      <tunnel_outside_address><ip_address>{}</ip_address></tunnel_outside_address>\n      <tunnel_inside_address><ip_address>{}</ip_address><network_mask>255.255.255.252</network_mask><network_cidr>30</network_cidr></tunnel_inside_address>\n      <bgp><asn>{}</asn><hold_time>30</hold_time></bgp>\n    </customer_gateway>\n    <vpn_gateway>\n      <tunnel_outside_address><ip_address>{}</ip_address></tunnel_outside_address>\n      <tunnel_inside_address><ip_address>{}</ip_address><network_mask>255.255.255.252</network_mask><network_cidr>30</network_cidr></tunnel_inside_address>\n      <bgp><asn>{}</asn><hold_time>30</hold_time></bgp>\n    </vpn_gateway>\n    <ike><pre_shared_key>{}</pre_shared_key></ike>\n  </ipsec_tunnel>\n",
            xml(cgw["IpAddress"].as_str().unwrap_or_default()),
            host(2),
            xml(cgw["BgpAsn"].as_str().unwrap_or_default()),
            s("OutsideIpAddress"),
            host(1),
            side_asn.as_i64().map(|n| n.to_string()).unwrap_or_else(|| xml(side_asn.as_str().unwrap_or("64512"))),
            s("PreSharedKey"),
        ));
    }
    out.push_str("</vpn_connection>\n");
    out
}

impl Ec2 {
    fn vpn_connections_using(&self, ctx: &RequestContext, field: &str, id: &str) -> bool {
        self.all(ctx, VPN)
            .iter()
            .any(|c| c.body[field] == id && c.body["State"] != "deleted")
    }

    /// Whether a virtual private gateway is attached to the VPC.
    pub(crate) fn has_vpn_gateway(&self, ctx: &RequestContext, vpc: &str) -> bool {
        self.all(ctx, VGW).iter().any(|g| attached_to(&g.body, vpc))
    }

    pub(crate) fn vpn(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        match op {
            "CreateVpnGateway" => {
                if text(b, "Type") != "ipsec.1" {
                    return Err(bad("The only supported VPN gateway type is ipsec.1"));
                }
                let asn = match b.get("AmazonSideAsn") {
                    Some(v) => number(v)
                        .filter(|n| {
                            (64512..=65534).contains(n)
                                || (4_200_000_000..=4_294_967_294).contains(n)
                                || matches!(n, 7224 | 9059 | 10124 | 17493)
                        })
                        .ok_or_else(|| bad("AmazonSideAsn must be a private ASN"))?,
                    None => 64512,
                };
                let id = self.id("vgw");
                let mut body = json!({
                    "VpnGatewayId": id, "State": "available", "Type": "ipsec.1",
                    "AmazonSideAsn": asn, "VpcAttachments": [], "Tags": tags(input, "vpn-gateway"),
                });
                if let Some(az) = opt(b, "AvailabilityZone") {
                    body["AvailabilityZone"] = json!(az);
                }
                self.create(ctx, VGW, &id, body.clone())?;
                Ok(self.render(ctx, VGW, &json!({ "VpnGateway": body })))
            }
            "DescribeVpnGateways" => {
                let items: Vec<Value> = self
                    .views(ctx, VGW)
                    .into_iter()
                    .map(|mut g| {
                        g["Attachment"] = g["VpcAttachments"].clone();
                        g
                    })
                    .collect();
                self.describe(
                    ctx,
                    input,
                    VGW,
                    "VpnGatewayId",
                    "VpnGatewayId",
                    "VpnGateways",
                    items,
                )
            }
            "AttachVpnGateway" => {
                let id = text(b, "VpnGatewayId");
                let vpc = text(b, "VpcId");
                let rec = self.current(ctx, VGW, &id)?;
                self.need(ctx, "vpc", &vpc)?;
                if !attached_to(&rec.body, &vpc) {
                    if list(&rec.body["VpcAttachments"])
                        .iter()
                        .any(|a| a["State"] == "attached")
                        || self.has_vpn_gateway(ctx, &vpc)
                    {
                        return Err(invalid(
                            "VpnGatewayAttachmentLimitExceeded",
                            "A VPC and a virtual private gateway each hold one attachment",
                        ));
                    }
                    let mut body = rec.body.clone();
                    body["VpcAttachments"] = json!([{"VpcId": vpc, "State": "attached"}]);
                    self.save(ctx, rec, body)?;
                }
                Ok(self.render(
                    ctx,
                    VGW,
                    &json!({"VpcAttachment": {"VpcId": vpc, "State": "attaching"}}),
                ))
            }
            "DetachVpnGateway" => {
                let id = text(b, "VpnGatewayId");
                let vpc = text(b, "VpcId");
                let rec = self.current(ctx, VGW, &id)?;
                if !attached_to(&rec.body, &vpc) {
                    return Err(invalid(
                        "InvalidVpnGatewayAttachment.NotFound",
                        &format!("The attachment of {id} to {vpc} does not exist"),
                    ));
                }
                let mut body = rec.body.clone();
                body["VpcAttachments"] = json!([{"VpcId": vpc, "State": "detached"}]);
                self.save(ctx, rec, body)?;
                Ok(self.render(ctx, VGW, &json!({})))
            }
            "DeleteVpnGateway" => {
                let id = text(b, "VpnGatewayId");
                let rec = self.current(ctx, VGW, &id)?;
                if list(&rec.body["VpcAttachments"])
                    .iter()
                    .any(|a| a["State"] == "attached")
                    || self.vpn_connections_using(ctx, "VpnGatewayId", &id)
                {
                    return Err(state_error(format!(
                        "The VPN gateway {id} is attached to a VPC or used by a VPN connection"
                    )));
                }
                let mut body = rec.body.clone();
                body["State"] = json!("deleted");
                self.save(ctx, rec, body)?;
                Ok(self.render(ctx, VGW, &json!({"Return": true})))
            }
            "CreateCustomerGateway" => self.create_customer_gateway(ctx, input),
            "DescribeCustomerGateways" => self.describe(
                ctx,
                input,
                CGW,
                "CustomerGatewayId",
                "CustomerGatewayId",
                "CustomerGateways",
                self.views(ctx, CGW),
            ),
            "DeleteCustomerGateway" => {
                let id = text(b, "CustomerGatewayId");
                let rec = self.current(ctx, CGW, &id)?;
                if self.vpn_connections_using(ctx, "CustomerGatewayId", &id) {
                    return Err(state_error(format!(
                        "The customer gateway {id} is used by a VPN connection"
                    )));
                }
                let mut body = rec.body.clone();
                body["State"] = json!("deleted");
                self.save(ctx, rec, body)?;
                Ok(self.render(ctx, CGW, &json!({"Return": true})))
            }
            "CreateVpnConnection" => self.create_vpn_connection(ctx, input),
            "DescribeVpnConnections" => self.describe(
                ctx,
                input,
                VPN,
                "VpnConnectionId",
                "VpnConnectionId",
                "VpnConnections",
                self.views(ctx, VPN),
            ),
            _ => {
                let id = text(b, "VpnConnectionId");
                let rec: CrudRecord = self.current(ctx, VPN, &id)?;
                let mut body = rec.body.clone();
                body["State"] = json!("deleted");
                self.save(ctx, rec, body)?;
                self.drop_attachment_of(ctx, &id)?;
                Ok(self.render(ctx, VPN, &json!({"Return": true})))
            }
        }
    }

    fn create_customer_gateway(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        if text(b, "Type") != "ipsec.1" {
            return Err(bad("The only supported customer gateway type is ipsec.1"));
        }
        let certificate = opt(b, "CertificateArn");
        let ip = opt(b, "IpAddress").or(opt(b, "PublicIp"));
        if ip.is_none() && certificate.is_none() {
            return Err(missing("IpAddress"));
        }
        if ip.is_some_and(|a| a.parse::<Ipv4Addr>().is_err()) {
            return Err(bad("IpAddress is not a valid IPv4 address"));
        }
        let asn = match b.get("BgpAsn").or(b.get("BgpAsnExtended")) {
            Some(v) => number(v)
                .filter(|n| (1..=4_294_967_294).contains(n))
                .ok_or_else(|| bad("BgpAsn is out of range"))?,
            None => 65000,
        }
        .to_string();
        let device = opt(b, "DeviceName");
        let same = self.views(ctx, CGW).into_iter().find(|g| {
            g["State"] != "deleted"
                && g["IpAddress"].as_str() == ip
                && g["BgpAsn"] == asn.as_str()
                && g["CertificateArn"].as_str() == certificate
                && g["DeviceName"].as_str() == device
        });
        if let Some(gateway) = same {
            return Ok(self.render(ctx, CGW, &json!({ "CustomerGateway": gateway })));
        }
        let id = self.id("cgw");
        let mut body = json!({
            "CustomerGatewayId": id, "State": "available", "Type": "ipsec.1", "BgpAsn": asn,
            "Tags": tags(input, "customer-gateway"),
        });
        for (key, value) in [
            ("IpAddress", ip),
            ("CertificateArn", certificate),
            ("DeviceName", device),
        ] {
            if let Some(v) = value {
                body[key] = json!(v);
            }
        }
        self.create(ctx, CGW, &id, body.clone())?;
        Ok(self.render(ctx, CGW, &json!({ "CustomerGateway": body })))
    }

    fn create_vpn_connection(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        refuse(b, &["VpnConcentratorId"])?;
        if text(b, "Type") != "ipsec.1" {
            return Err(bad("The only supported VPN connection type is ipsec.1"));
        }
        if opt(b, "PreSharedKeyStorage").is_some_and(|s| s != "Standard") {
            return Err(bad("MCLE stores pre-shared keys with the connection only"));
        }
        let cgw_id = text(b, "CustomerGatewayId");
        let cgw = self.current(ctx, CGW, &cgw_id)?.body;
        let (vgw, tgw) = (opt(b, "VpnGatewayId"), opt(b, "TransitGatewayId"));
        let side_asn = match (vgw, tgw) {
            (Some(v), None) => self.current(ctx, VGW, v)?.body["AmazonSideAsn"].clone(),
            (None, Some(t)) => {
                self.current(ctx, "transit_gateway", t)?.body["Options"]["AmazonSideAsn"].clone()
            }
            _ => return Err(bad("Give one of VpnGatewayId and TransitGatewayId")),
        };
        let given = &b["Options"];
        let acceleration = truthy(&given["EnableAcceleration"]);
        if acceleration && tgw.is_none() {
            return Err(bad("Acceleration needs a connection on a transit gateway"));
        }
        let asked = list(&given["TunnelOptions"]);
        if asked.len() > 2 {
            return Err(bad("A VPN connection has two tunnels"));
        }
        let mut tunnels = Vec::new();
        for n in 0..2u32 {
            let t = asked.get(n as usize).cloned().unwrap_or(json!({}));
            let octet = || self.host.ids.pick_alphabet(2, b"0123456789");
            let block = (self.host.ids.alnum(8).bytes().map(u32::from).sum::<u32>() + n) % 64;
            let inside = match opt(&t, "TunnelInsideCidr") {
                Some(c) => {
                    let parsed = Cidr::parse(c)?;
                    let link_local = Cidr::parse("169.254.0.0/16")?;
                    if parsed.len != 30 || !link_local.contains(&parsed) {
                        return Err(bad("TunnelInsideCidr must be a /30 in 169.254.0.0/16"));
                    }
                    c.to_string()
                }
                None => format!("169.254.{}.{}/30", 10 + n, block * 4),
            };
            let key = match opt(&t, "PreSharedKey") {
                Some(k) => {
                    let ok = (8..=64).contains(&k.len())
                        && !k.starts_with('0')
                        && k.chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_');
                    if !ok {
                        return Err(bad("Invalid PreSharedKey"));
                    }
                    k.to_string()
                }
                None => format!("k{}", self.host.ids.alnum(31)),
            };
            let mut tunnel = t.clone();
            tunnel["OutsideIpAddress"] = json!(format!("52.{}.{}.{}", n + 1, octet(), octet()));
            tunnel["TunnelInsideCidr"] = json!(inside);
            tunnel["PreSharedKey"] = json!(key);
            tunnels.push(tunnel);
        }
        let mut options = json!({
            "EnableAcceleration": acceleration,
            "StaticRoutesOnly": truthy(&given["StaticRoutesOnly"]),
            "TunnelInsideIpVersion": opt(given, "TunnelInsideIpVersion").unwrap_or("ipv4"),
            "LocalIpv4NetworkCidr": opt(given, "LocalIpv4NetworkCidr").unwrap_or("0.0.0.0/0"),
            "RemoteIpv4NetworkCidr": opt(given, "RemoteIpv4NetworkCidr").unwrap_or("0.0.0.0/0"),
            "OutsideIpAddressType": opt(given, "OutsideIpAddressType").unwrap_or("PublicIpv4"),
            "TunnelOptions": tunnels,
        });
        for k in [
            "TransportTransitGatewayAttachmentId",
            "LocalIpv6NetworkCidr",
            "RemoteIpv6NetworkCidr",
        ] {
            if let Some(v) = opt(given, k) {
                options[k] = json!(v);
            }
        }
        let id = self.id("vpn");
        let telemetry: Vec<Value> = tunnels
            .iter()
            .map(|t| {
                json!({"OutsideIpAddress": t["OutsideIpAddress"], "Status": "DOWN",
                    "AcceptedRouteCount": 0, "LastStatusChange": self.now_iso()})
            })
            .collect();
        let mut body = json!({
            "VpnConnectionId": id, "CustomerGatewayId": cgw_id, "Type": "ipsec.1",
            "State": "available", "Category": "VPN", "GatewayAssociationState": "associated",
            "CustomerGatewayConfiguration": configuration(&id, &cgw, &side_asn, &tunnels),
            "Options": options, "Routes": [], "VgwTelemetry": telemetry,
            "Tags": tags(input, "vpn-connection"),
        });
        if let Some(v) = vgw {
            body["VpnGatewayId"] = json!(v);
        }
        if let Some(t) = tgw {
            body["TransitGatewayId"] = json!(t);
        }
        self.create(ctx, VPN, &id, body.clone())?;
        if let Some(t) = tgw {
            self.attach_vpn(ctx, t, &id)?;
        }
        Ok(self.render(ctx, VPN, &json!({ "VpnConnection": shown(body) })))
    }
}
