//! Transit gateways, their attachments (VPC, VPN and peering), route tables and routes. An
//! attachment's association and propagations are held by the route tables.

use crate::common::{
    bad, dry_run, list, missing, number, opt, page, refuse, shown, tags, text, truthy, Cidr,
};
use crate::{filters, invalid, matches, strings, Ec2};
use mcle_sdk::crud::CrudRecord;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

const TGW: &str = "transit_gateway";
const VPC_ATTACHMENT: &str = "transit_gateway_vpc_attachment";
/// VPN and peering attachments.
const ATTACHMENT: &str = "transit_gateway_attachment";
const TABLE: &str = "transit_gateway_route_table";

/// `Options` with every member EC2 reports, the request's values winning.
fn options(defaults: Value, given: &Value) -> Value {
    let mut out = defaults;
    for (k, v) in given.as_object().into_iter().flatten() {
        if !v.is_null() {
            out[k] = v.clone();
        }
    }
    out
}

/// Fills in the default route-table IDs for whichever defaults are enabled.
fn default_tables(opts: &mut Value, fresh: impl FnOnce() -> String) {
    let fields = [
        (
            "DefaultRouteTableAssociation",
            "AssociationDefaultRouteTableId",
        ),
        (
            "DefaultRouteTablePropagation",
            "PropagationDefaultRouteTableId",
        ),
    ];
    let existing = fields
        .iter()
        .find_map(|(_, id)| opts[*id].as_str().map(str::to_string));
    let rtb = existing.unwrap_or_else(fresh);
    for (flag, id) in fields {
        if opts[flag] == "enable" && opts[id].as_str().is_none() {
            opts[id] = json!(rtb);
        }
    }
}

fn state_error(message: String) -> CloudError {
    invalid("IncorrectState", &message)
}

/// An attachment as one transit gateway sees it.
struct Link {
    id: String,
    kind: &'static str,
    resource: String,
    state: String,
}

impl Link {
    fn live(&self) -> bool {
        !matches!(self.state.as_str(), "deleted" | "rejected")
    }

    fn view(&self) -> Value {
        json!({"TransitGatewayAttachmentId": self.id, "ResourceId": self.resource, "ResourceType": self.kind})
    }
}

fn link_of(ty: &str, body: &Value, tgw: &str) -> Option<Link> {
    let id = body["TransitGatewayAttachmentId"].as_str()?.to_string();
    let state = body["State"].as_str().unwrap_or_default().to_string();
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let (kind, resource) = if ty == VPC_ATTACHMENT {
        if body["TransitGatewayId"] != tgw {
            return None;
        }
        ("vpc", s(&body["VpcId"]))
    } else if body["_vpn"].is_string() {
        if body["TransitGatewayId"] != tgw {
            return None;
        }
        ("vpn", s(&body["_vpn"]))
    } else {
        let (a, b) = (
            &body["RequesterTgwInfo"]["TransitGatewayId"],
            &body["AccepterTgwInfo"]["TransitGatewayId"],
        );
        if a == tgw {
            ("peering", s(b))
        } else if b == tgw {
            ("peering", s(a))
        } else {
            return None;
        }
    };
    Some(Link {
        id,
        kind,
        resource,
        state,
    })
}

impl Ec2 {
    fn links(&self, ctx: &RequestContext, tgw: &str) -> Vec<Link> {
        [VPC_ATTACHMENT, ATTACHMENT]
            .iter()
            .flat_map(|ty| {
                self.all(ctx, ty)
                    .into_iter()
                    .filter_map(move |r| link_of(ty, &r.body, tgw))
            })
            .collect()
    }

    /// Creates the records of the default route tables the gateways name.
    pub(crate) fn sync_route_tables(&self, ctx: &RequestContext) -> Result<(), CloudError> {
        for gw in self.all(ctx, TGW) {
            if gw.body["State"] == "deleted" {
                continue;
            }
            let o = &gw.body["Options"];
            for field in [
                "AssociationDefaultRouteTableId",
                "PropagationDefaultRouteTableId",
            ] {
                let Some(rtb) = o[field].as_str() else {
                    continue;
                };
                if self.get(ctx, TABLE, rtb).is_none() {
                    self.create(ctx, TABLE, rtb, self.new_table(rtb, &gw.name, json!([])))?;
                }
            }
        }
        Ok(())
    }

    fn new_table(&self, id: &str, tgw: &str, tags: Value) -> Value {
        json!({
            "TransitGatewayRouteTableId": id, "TransitGatewayId": tgw, "State": "available",
            "CreationTime": self.now_iso(), "Tags": tags,
            "_associations": [], "_propagations": [], "_routes": [],
        })
    }

    fn table_view(&self, ctx: &RequestContext, body: &Value) -> Value {
        let o = self
            .get(
                ctx,
                TGW,
                body["TransitGatewayId"].as_str().unwrap_or_default(),
            )
            .map(|r| r.body["Options"].clone())
            .unwrap_or(Value::Null);
        let id = &body["TransitGatewayRouteTableId"];
        let mut out = shown(body.clone());
        out["DefaultAssociationRouteTable"] = json!(
            o["DefaultRouteTableAssociation"] == "enable"
                && o["AssociationDefaultRouteTableId"] == *id
        );
        out["DefaultPropagationRouteTable"] = json!(
            o["DefaultRouteTablePropagation"] == "enable"
                && o["PropagationDefaultRouteTableId"] == *id
        );
        out
    }

    fn edit_table(
        &self,
        ctx: &RequestContext,
        id: &str,
        field: &str,
        attachment: &str,
        add: bool,
    ) -> Result<(), CloudError> {
        let Some(rec) = self.get(ctx, TABLE, id) else {
            return Ok(());
        };
        let mut items = strings(rec.body.get(field));
        items.retain(|a| a != attachment);
        if add {
            items.push(attachment.to_string());
        }
        let mut body = rec.body.clone();
        body[field] = json!(items);
        self.save(ctx, rec, body)?;
        Ok(())
    }

    /// Puts a new attachment in the gateway's default route tables.
    fn join_defaults(
        &self,
        ctx: &RequestContext,
        tgw: &str,
        attachment: &str,
        propagate: bool,
    ) -> Result<(), CloudError> {
        self.sync_route_tables(ctx)?;
        let Some(o) = self.get(ctx, TGW, tgw).map(|r| r.body["Options"].clone()) else {
            return Ok(());
        };
        for (flag, id, field) in [
            (
                "DefaultRouteTableAssociation",
                "AssociationDefaultRouteTableId",
                "_associations",
            ),
            (
                "DefaultRouteTablePropagation",
                "PropagationDefaultRouteTableId",
                "_propagations",
            ),
        ] {
            if o[flag] == "enable" && (propagate || field == "_associations") {
                if let Some(rtb) = o[id].as_str() {
                    self.edit_table(ctx, rtb, field, attachment, true)?;
                }
            }
        }
        Ok(())
    }

    fn leave_tables(&self, ctx: &RequestContext, attachment: &str) -> Result<(), CloudError> {
        for t in self.all(ctx, TABLE) {
            for field in ["_associations", "_propagations"] {
                self.edit_table(ctx, &t.name, field, attachment, false)?;
            }
        }
        Ok(())
    }

    pub(crate) fn attach_vpn(
        &self,
        ctx: &RequestContext,
        tgw: &str,
        vpn: &str,
    ) -> Result<(), CloudError> {
        let id = self.id("tgw-attach");
        let (account, _) = Self::parent(ctx);
        let body = json!({
            "TransitGatewayAttachmentId": id, "TransitGatewayId": tgw, "State": "available",
            "TransitGatewayOwnerId": account, "ResourceOwnerId": account,
            "CreationTime": self.now_iso(), "Tags": [], "_vpn": vpn,
        });
        self.create(ctx, ATTACHMENT, &id, body)?;
        self.join_defaults(ctx, tgw, &id, true)
    }

    pub(crate) fn drop_attachment_of(
        &self,
        ctx: &RequestContext,
        vpn: &str,
    ) -> Result<(), CloudError> {
        for rec in self.all(ctx, ATTACHMENT) {
            if rec.body["_vpn"] == vpn {
                self.leave_tables(ctx, &rec.name)?;
                let mut body = rec.body.clone();
                body["State"] = json!("deleted");
                self.save(ctx, rec, body)?;
            }
        }
        Ok(())
    }

    /// The routes of a table: static ones, and those propagated by VPC attachments for prefixes
    /// without a static route. VPN attachments propagate only what BGP would announce: nothing.
    fn routes(&self, ctx: &RequestContext, table: &Value) -> Vec<Value> {
        let tgw = table["TransitGatewayId"].as_str().unwrap_or_default();
        let links = self.links(ctx, tgw);
        let find = |id: &str| links.iter().find(|l| l.id == id && l.live());
        let mut out: Vec<Value> = list(&table["_routes"])
            .into_iter()
            .map(|r| {
                let link = r["Attachment"].as_str().and_then(find);
                let mut route = json!({
                    "DestinationCidrBlock": r["Cidr"], "Type": "static",
                    "State": if link.is_some() { "active" } else { "blackhole" },
                });
                if let Some(l) = link {
                    route["TransitGatewayAttachments"] = json!([l.view()]);
                }
                route
            })
            .collect();
        let statics: Vec<Value> = out
            .iter()
            .map(|r| r["DestinationCidrBlock"].clone())
            .collect();
        for id in strings(table.get("_propagations")) {
            let Some(link) = find(&id).filter(|l| l.kind == "vpc" && l.state == "available") else {
                continue;
            };
            let Some(vpc) = self.get(ctx, "vpc", &link.resource) else {
                continue;
            };
            let v4 = list(&vpc.body["CidrBlockAssociationSet"])
                .into_iter()
                .map(|a| a["CidrBlock"].clone());
            let v6 = list(&vpc.body["Ipv6CidrBlockAssociationSet"])
                .into_iter()
                .map(|a| a["Ipv6CidrBlock"].clone());
            for cidr in v4.chain(v6) {
                if cidr.is_null() || statics.contains(&cidr) {
                    continue;
                }
                match out.iter_mut().find(|r| r["DestinationCidrBlock"] == cidr) {
                    Some(r) => {
                        if let Some(a) = r["TransitGatewayAttachments"].as_array_mut() {
                            a.push(link.view());
                        }
                    }
                    None => out.push(json!({
                        "DestinationCidrBlock": cidr, "Type": "propagated", "State": "active",
                        "TransitGatewayAttachments": [link.view()],
                    })),
                }
            }
        }
        out
    }

    fn table(&self, ctx: &RequestContext, b: &Value) -> Result<CrudRecord, CloudError> {
        self.sync_route_tables(ctx)?;
        let id = text(b, "TransitGatewayRouteTableId");
        self.current(ctx, TABLE, &id)
    }

    pub(crate) fn transit_gateway(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        dry_run(input)?;
        if op.contains("PeeringAttachment") {
            return self.peering_attachment(ctx, op, input);
        }
        if op.contains("RouteTable") || op.contains("Route") {
            return self.tgw_routing(ctx, op, input);
        }
        let b = &input.body;
        let (account, _) = Self::parent(ctx);
        let region = Self::region(ctx);
        match op {
            "CreateTransitGateway" => {
                let id = self.id("tgw");
                let mut opts = options(
                    json!({
                        "AmazonSideAsn": "64512", "AutoAcceptSharedAttachments": "disable",
                        "DefaultRouteTableAssociation": "enable", "DefaultRouteTablePropagation": "enable",
                        "VpnEcmpSupport": "enable", "DnsSupport": "enable",
                        "SecurityGroupReferencingSupport": "disable", "MulticastSupport": "disable",
                    }),
                    &b["Options"],
                );
                default_tables(&mut opts, || self.id("tgw-rtb"));
                let body = json!({
                    "TransitGatewayId": id,
                    "TransitGatewayArn": format!("arn:aws:ec2:{region}:{account}:transit-gateway/{id}"),
                    "State": "available", "OwnerId": account,
                    "Description": b.get("Description").cloned().unwrap_or(json!("")),
                    "CreationTime": self.now_iso(), "Options": opts, "Tags": tags(input, "transit-gateway"),
                });
                self.create(ctx, TGW, &id, body.clone())?;
                self.sync_route_tables(ctx)?;
                Ok(self.render(ctx, TGW, &json!({ "TransitGateway": body })))
            }
            "ModifyTransitGateway" => {
                let id = text(b, "TransitGatewayId");
                let rec = self.current(ctx, TGW, &id)?;
                let mut body = rec.body.clone();
                if let Some(d) = b.get("Description") {
                    body["Description"] = d.clone();
                }
                body["Options"] = options(body["Options"].clone(), &b["Options"]);
                for k in [
                    "AssociationDefaultRouteTableId",
                    "PropagationDefaultRouteTableId",
                ] {
                    if let Some(rtb) = b["Options"][k].as_str() {
                        if self.current(ctx, TABLE, rtb)?.body["TransitGatewayId"] != id.as_str() {
                            return Err(bad(&format!("{rtb} is not a route table of {id}")));
                        }
                    }
                }
                default_tables(&mut body["Options"], || self.id("tgw-rtb"));
                let rec = self.save(ctx, rec, body)?;
                self.sync_route_tables(ctx)?;
                Ok(self.render(ctx, TGW, &json!({ "TransitGateway": rec.body })))
            }
            "DeleteTransitGateway" => {
                let id = text(b, "TransitGatewayId");
                let rec = self.current(ctx, TGW, &id)?;
                if self.links(ctx, &id).iter().any(Link::live) {
                    return Err(state_error(format!("{id} has non-deleted attachments")));
                }
                for t in self.all(ctx, TABLE) {
                    if t.body["TransitGatewayId"] == id.as_str() {
                        self.remove(ctx, &t, TABLE);
                    }
                }
                let mut body = rec.body.clone();
                body["State"] = json!("deleted");
                self.save(ctx, rec, body.clone())?;
                body["State"] = json!("deleting");
                Ok(self.render(ctx, TGW, &json!({ "TransitGateway": body })))
            }
            "CreateTransitGatewayVpcAttachment" => {
                let tgw = text(b, "TransitGatewayId");
                self.current(ctx, TGW, &tgw)?;
                let vpc = text(b, "VpcId");
                self.need(ctx, "vpc", &vpc)?;
                if self
                    .links(ctx, &tgw)
                    .iter()
                    .any(|l| l.live() && l.resource == vpc)
                {
                    return Err(invalid(
                        "DuplicateTransitGatewayAttachment",
                        &format!("{vpc} is already attached to {tgw}"),
                    ));
                }
                let id = self.id("tgw-attach");
                let body = json!({
                    "TransitGatewayAttachmentId": id, "TransitGatewayId": tgw, "VpcId": vpc,
                    "VpcOwnerId": account, "State": "available", "SubnetIds": strings(b.get("SubnetIds")),
                    "CreationTime": self.now_iso(),
                    "Options": options(json!({
                        "DnsSupport": "enable", "SecurityGroupReferencingSupport": "enable",
                        "Ipv6Support": "disable", "ApplianceModeSupport": "disable",
                    }), &b["Options"]),
                    "Tags": tags(input, "transit-gateway-attachment"),
                });
                self.create(ctx, VPC_ATTACHMENT, &id, body.clone())?;
                self.join_defaults(ctx, &tgw, &id, true)?;
                Ok(self.render(
                    ctx,
                    VPC_ATTACHMENT,
                    &json!({ "TransitGatewayVpcAttachment": body }),
                ))
            }
            "ModifyTransitGatewayVpcAttachment" => {
                let id = text(b, "TransitGatewayAttachmentId");
                let rec = self.current(ctx, VPC_ATTACHMENT, &id)?;
                let mut body = rec.body.clone();
                let mut subnets = strings(body.get("SubnetIds"));
                let remove = strings(b.get("RemoveSubnetIds"));
                subnets.retain(|s| !remove.contains(s));
                for s in strings(b.get("AddSubnetIds")) {
                    if !subnets.contains(&s) {
                        subnets.push(s);
                    }
                }
                body["SubnetIds"] = json!(subnets);
                body["Options"] = options(body["Options"].clone(), &b["Options"]);
                let rec = self.save(ctx, rec, body)?;
                Ok(self.render(
                    ctx,
                    VPC_ATTACHMENT,
                    &json!({ "TransitGatewayVpcAttachment": shown(rec.body) }),
                ))
            }
            "DescribeTransitGatewayAttachments" => {
                self.sync_route_tables(ctx)?;
                let tables = self.all(ctx, TABLE);
                let mut items = Vec::new();
                for gw in self.all(ctx, TGW) {
                    for l in self.links(ctx, &gw.name) {
                        // A peering within one region is listed once, on the requester's side.
                        if items
                            .iter()
                            .any(|i: &Value| i["TransitGatewayAttachmentId"] == l.id.as_str())
                        {
                            continue;
                        }
                        let tags = [VPC_ATTACHMENT, ATTACHMENT]
                            .iter()
                            .find_map(|ty| self.get(ctx, ty, &l.id))
                            .map(|r| (r.body["Tags"].clone(), r.body["CreationTime"].clone()))
                            .unwrap_or_default();
                        let mut item = l.view();
                        item["TransitGatewayId"] = json!(gw.name);
                        item["TransitGatewayOwnerId"] = json!(account);
                        item["ResourceOwnerId"] = json!(account);
                        item["State"] = json!(l.state);
                        item["Tags"] = tags.0;
                        item["CreationTime"] = tags.1;
                        let table = tables.iter().find(|t| {
                            t.body["TransitGatewayId"] == gw.name.as_str()
                                && strings(t.body.get("_associations")).contains(&l.id)
                        });
                        if let Some(t) = table {
                            item["Association"] = json!({
                                "TransitGatewayRouteTableId": t.name, "State": "associated",
                            });
                        }
                        items.push(item);
                    }
                }
                self.describe(
                    ctx,
                    input,
                    ATTACHMENT,
                    "TransitGatewayAttachmentIds",
                    "TransitGatewayAttachmentId",
                    "TransitGatewayAttachments",
                    items,
                )
            }
            _ => {
                let id = text(b, "TransitGatewayAttachmentId");
                let rec = self.current(ctx, VPC_ATTACHMENT, &id)?;
                self.leave_tables(ctx, &id)?;
                let mut body = rec.body.clone();
                body["State"] = json!("deleted");
                self.save(ctx, rec, body.clone())?;
                body["State"] = json!("deleting");
                Ok(self.render(
                    ctx,
                    VPC_ATTACHMENT,
                    &json!({ "TransitGatewayVpcAttachment": shown(body) }),
                ))
            }
        }
    }

    fn tgw_routing(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        match op {
            "CreateTransitGatewayRouteTable" => {
                let tgw = text(b, "TransitGatewayId");
                self.current(ctx, TGW, &tgw)?;
                let id = self.id("tgw-rtb");
                let body = self.new_table(&id, &tgw, tags(input, "transit-gateway-route-table"));
                self.create(ctx, TABLE, &id, body.clone())?;
                let view = self.table_view(ctx, &body);
                Ok(self.render(ctx, TABLE, &json!({ "TransitGatewayRouteTable": view })))
            }
            "DescribeTransitGatewayRouteTables" => {
                self.sync_route_tables(ctx)?;
                let items: Vec<Value> = self
                    .all(ctx, TABLE)
                    .iter()
                    .map(|t| self.table_view(ctx, &t.body))
                    .collect();
                self.describe(
                    ctx,
                    input,
                    TABLE,
                    "TransitGatewayRouteTableIds",
                    "TransitGatewayRouteTableId",
                    "TransitGatewayRouteTables",
                    items,
                )
            }
            "DeleteTransitGatewayRouteTable" => {
                let rec = self.table(ctx, b)?;
                let view = self.table_view(ctx, &rec.body);
                let default = truthy(&view["DefaultAssociationRouteTable"])
                    || truthy(&view["DefaultPropagationRouteTable"]);
                if default || !strings(rec.body.get("_associations")).is_empty() {
                    return Err(state_error(format!(
                        "{} is a default route table or still has associations",
                        rec.name
                    )));
                }
                self.remove(ctx, &rec, TABLE);
                let mut out = view;
                out["State"] = json!("deleting");
                Ok(self.render(ctx, TABLE, &json!({ "TransitGatewayRouteTable": out })))
            }
            "AssociateTransitGatewayRouteTable"
            | "DisassociateTransitGatewayRouteTable"
            | "EnableTransitGatewayRouteTablePropagation"
            | "DisableTransitGatewayRouteTablePropagation" => {
                refuse(b, &["TransitGatewayRouteTableAnnouncementId"])?;
                let table = self.table(ctx, b)?;
                let tgw = text(&table.body, "TransitGatewayId");
                let id = text(b, "TransitGatewayAttachmentId");
                if id.is_empty() {
                    return Err(missing("TransitGatewayAttachmentId"));
                }
                let link = self
                    .links(ctx, &tgw)
                    .into_iter()
                    .find(|l| l.id == id && l.live())
                    .ok_or_else(|| {
                        invalid(
                            "InvalidTransitGatewayAttachmentID.NotFound",
                            &format!("{id} is not an attachment of {tgw}"),
                        )
                    })?;
                let associating = !op.contains("Propagation");
                let adding = op.starts_with("Associate") || op.starts_with("Enable");
                let field = if associating {
                    "_associations"
                } else {
                    "_propagations"
                };
                let present = strings(table.body.get(field)).contains(&id);
                if adding && present {
                    return Err(invalid(
                        if associating {
                            "Resource.AlreadyAssociated"
                        } else {
                            "TransitGatewayRouteTablePropagation.Duplicate"
                        },
                        &format!("{id} is already in {}", table.name),
                    ));
                }
                if !adding && !present {
                    return Err(invalid(
                        if associating {
                            "InvalidAssociation.NotFound"
                        } else {
                            "TransitGatewayRouteTablePropagation.NotFound"
                        },
                        &format!("{id} is not in {}", table.name),
                    ));
                }
                if adding && link.state != "available" {
                    return Err(state_error(format!("{id} is {}", link.state)));
                }
                if adding && !associating && link.kind == "peering" {
                    return Err(state_error(
                        "A peering attachment does not propagate routes".into(),
                    ));
                }
                if adding && associating {
                    let elsewhere = self.all(ctx, TABLE).iter().any(|t| {
                        t.body["TransitGatewayId"] == tgw.as_str()
                            && strings(t.body.get("_associations")).contains(&id)
                    });
                    if elsewhere {
                        return Err(invalid(
                            "Resource.AlreadyAssociated",
                            &format!("{id} is already associated with a route table"),
                        ));
                    }
                }
                self.edit_table(ctx, &table.name, field, &id, adding)?;
                let mut out = link.view();
                out["TransitGatewayRouteTableId"] = json!(table.name);
                out["State"] = json!(match (associating, adding) {
                    (true, true) => "associating",
                    (true, false) => "disassociating",
                    (false, true) => "enabling",
                    (false, false) => "disabling",
                });
                let member = if associating {
                    "Association"
                } else {
                    "Propagation"
                };
                Ok(self.render(ctx, TABLE, &json!({ member: out })))
            }
            "GetTransitGatewayRouteTableAssociations"
            | "GetTransitGatewayRouteTablePropagations" => {
                let table = self.table(ctx, b)?;
                let tgw = text(&table.body, "TransitGatewayId");
                let (field, member, state) = if op.ends_with("Associations") {
                    ("_associations", "Associations", "associated")
                } else {
                    (
                        "_propagations",
                        "TransitGatewayRouteTablePropagations",
                        "enabled",
                    )
                };
                let links = self.links(ctx, &tgw);
                let f = filters(input);
                let items: Vec<Value> = strings(table.body.get(field))
                    .iter()
                    .filter_map(|id| links.iter().find(|l| l.id == *id && l.live()))
                    .map(|l| {
                        let mut v = l.view();
                        v["State"] = json!(state);
                        v
                    })
                    .filter(|v| matches(v, &f))
                    .collect();
                Ok(self.render(ctx, TABLE, &page(input, member, items)?))
            }
            "CreateTransitGatewayRoute" => {
                let table = self.table(ctx, b)?;
                let cidr = text(b, "DestinationCidrBlock");
                Cidr::parse(&cidr)?;
                let tgw = text(&table.body, "TransitGatewayId");
                let attachment = opt(b, "TransitGatewayAttachmentId");
                let blackhole = truthy(&b["Blackhole"]);
                match attachment {
                    Some(id) if !blackhole => {
                        if !self
                            .links(ctx, &tgw)
                            .iter()
                            .any(|l| l.id == id && l.state == "available")
                        {
                            return Err(invalid(
                                "InvalidTransitGatewayAttachmentID.NotFound",
                                &format!("{id} is not an available attachment of {tgw}"),
                            ));
                        }
                    }
                    None if blackhole => {}
                    _ => return Err(bad("Give one of TransitGatewayAttachmentId and Blackhole")),
                }
                let mut routes = list(&table.body["_routes"]);
                if routes.iter().any(|r| r["Cidr"] == cidr.as_str()) {
                    return Err(invalid(
                        "RouteAlreadyExists",
                        &format!("A route to {cidr} already exists"),
                    ));
                }
                routes.push(json!({"Cidr": cidr, "Attachment": attachment}));
                let mut body = table.body.clone();
                body["_routes"] = json!(routes);
                let table = self.save(ctx, table, body)?;
                let route = self
                    .routes(ctx, &table.body)
                    .into_iter()
                    .find(|r| r["DestinationCidrBlock"] == cidr.as_str());
                Ok(self.render(ctx, TABLE, &json!({ "Route": route })))
            }
            "DeleteTransitGatewayRoute" => {
                let table = self.table(ctx, b)?;
                let cidr = text(b, "DestinationCidrBlock");
                let route = self
                    .routes(ctx, &table.body)
                    .into_iter()
                    .find(|r| r["Type"] == "static" && r["DestinationCidrBlock"] == cidr.as_str())
                    .ok_or_else(|| {
                        invalid(
                            "InvalidRoute.NotFound",
                            &format!("There is no static route to {cidr}"),
                        )
                    })?;
                let mut routes = list(&table.body["_routes"]);
                routes.retain(|r| r["Cidr"] != cidr.as_str());
                let mut body = table.body.clone();
                body["_routes"] = json!(routes);
                self.save(ctx, table, body)?;
                let mut out = route;
                out["State"] = json!("deleted");
                Ok(self.render(ctx, TABLE, &json!({ "Route": out })))
            }
            "SearchTransitGatewayRoutes" => self.search_routes(ctx, input),
            _ => Err(CloudError::not_implemented("ec2", op)),
        }
    }

    fn search_routes(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let table = self.table(ctx, &input.body)?;
        let wanted = filters(input);
        if wanted.is_empty() {
            return Err(missing("Filters"));
        }
        let mut routes = self.routes(ctx, &table.body);
        for (name, values) in &wanted {
            let blocks = || {
                values
                    .iter()
                    .map(|v| Cidr::parse(v))
                    .collect::<Result<Vec<_>, _>>()
            };
            let of =
                |r: &Value| Cidr::parse(r["DestinationCidrBlock"].as_str().unwrap_or_default());
            let any = |r: &Value, path: &str| {
                list(&r["TransitGatewayAttachments"])
                    .iter()
                    .any(|a| values.iter().any(|v| a[path] == v.as_str()))
            };
            match name.as_str() {
                "type" => routes.retain(|r| values.iter().any(|v| r["Type"] == v.as_str())),
                "state" => routes.retain(|r| values.iter().any(|v| r["State"] == v.as_str())),
                "attachment.transit-gateway-attachment-id" => {
                    routes.retain(|r| any(r, "TransitGatewayAttachmentId"));
                }
                "attachment.resource-id" => routes.retain(|r| any(r, "ResourceId")),
                "attachment.resource-type" => routes.retain(|r| any(r, "ResourceType")),
                "route-search.exact-match" => {
                    let w = blocks()?;
                    routes.retain(|r| of(r).is_ok_and(|c| w.contains(&c)));
                }
                "route-search.subnet-of-match" => {
                    let w = blocks()?;
                    routes.retain(|r| of(r).is_ok_and(|c| w.iter().any(|x| x.contains(&c))));
                }
                "route-search.supernet-of-match" => {
                    let w = blocks()?;
                    routes.retain(|r| of(r).is_ok_and(|c| w.iter().any(|x| c.contains(x))));
                }
                "route-search.longest-prefix-match" => {
                    let w = blocks()?;
                    let best = routes
                        .iter()
                        .filter_map(|r| of(r).ok())
                        .filter(|c| w.iter().any(|x| c.contains(x)))
                        .map(|c| c.len)
                        .max();
                    routes.retain(|r| {
                        of(r).is_ok_and(|c| Some(c.len) == best && w.iter().any(|x| c.contains(x)))
                    });
                }
                other => return Err(bad(&format!("MCLE does not support the filter {other}"))),
            }
        }
        if input
            .body
            .get("MaxResults")
            .is_some_and(|v| !number(v).is_some_and(|n| (5..=1000).contains(&n)))
        {
            return Err(bad("MaxResults must be between 5 and 1000"));
        }
        let mut out = page(input, "Routes", routes)?;
        out["AdditionalRoutesAvailable"] = json!(out.get("NextToken").is_some());
        Ok(self.render(ctx, TABLE, &out))
    }

    fn peering_attachment(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let (account, _) = Self::parent(ctx);
        let region = Self::region(ctx);
        if op == "CreateTransitGatewayPeeringAttachment" {
            let tgw = text(b, "TransitGatewayId");
            self.current(ctx, TGW, &tgw)?;
            let peer = text(b, "PeerTransitGatewayId");
            let (peer_account, peer_region) = (text(b, "PeerAccountId"), text(b, "PeerRegion"));
            let at = format!("{peer_account}/{peer_region}/{peer}");
            let found = self.generic.engine().get(&ctx.sandbox, TGW, &at);
            if peer == tgw || !found.is_some_and(|r| r.body["State"] != "deleted") {
                return Err(invalid(
                    "InvalidTransitGatewayID.NotFound",
                    &format!("{peer} does not exist in {peer_account} {peer_region}"),
                ));
            }
            let duplicate = self.all(ctx, ATTACHMENT).iter().any(|r| {
                link_of(ATTACHMENT, &r.body, &tgw).is_some_and(|l| l.live() && l.resource == peer)
            });
            if duplicate {
                return Err(invalid(
                    "DuplicateTransitGatewayAttachment",
                    &format!("{tgw} is already peered with {peer}"),
                ));
            }
            let id = self.id("tgw-attach");
            let mut body = json!({
                "TransitGatewayAttachmentId": id, "State": "pendingAcceptance",
                "RequesterTgwInfo": {"TransitGatewayId": tgw, "OwnerId": account, "Region": region},
                "AccepterTgwInfo": {"TransitGatewayId": peer, "OwnerId": peer_account, "Region": peer_region},
                "Status": {"Code": "pendingAcceptance", "Message": "Pending Acceptance"},
                "CreationTime": self.now_iso(), "Tags": tags(input, "transit-gateway-attachment"),
            });
            if !b["Options"]["DynamicRouting"].is_null() {
                body["Options"] = json!({"DynamicRouting": b["Options"]["DynamicRouting"]});
            }
            self.create(ctx, ATTACHMENT, &id, body.clone())?;
            if (peer_account.as_str(), peer_region.as_str()) != (account.as_str(), region.as_str())
            {
                let parent = format!("{peer_account}/{peer_region}");
                self.create_at(ctx, ATTACHMENT, &parent, &id, body.clone())?;
            }
            return Ok(self.render(
                ctx,
                ATTACHMENT,
                &json!({ "TransitGatewayPeeringAttachment": body }),
            ));
        }
        let peering = |r: &CrudRecord| r.body["RequesterTgwInfo"].is_object();
        if op == "DescribeTransitGatewayPeeringAttachments" {
            let items = self
                .all(ctx, ATTACHMENT)
                .into_iter()
                .filter(peering)
                .map(|r| r.body)
                .collect();
            return self.describe(
                ctx,
                input,
                ATTACHMENT,
                "TransitGatewayAttachmentIds",
                "TransitGatewayAttachmentId",
                "TransitGatewayPeeringAttachments",
                items,
            );
        }
        let id = text(b, "TransitGatewayAttachmentId");
        let rec = self.current(ctx, ATTACHMENT, &id)?;
        if !peering(&rec) {
            return Err(invalid(
                "InvalidTransitGatewayAttachmentID.NotFound",
                &format!("{id} is not a peering attachment"),
            ));
        }
        let mut body = rec.body.clone();
        let (requester, accepter) = (
            body["RequesterTgwInfo"].clone(),
            body["AccepterTgwInfo"].clone(),
        );
        let pending = body["State"] == "pendingAcceptance";
        let mut reply = None;
        match op {
            "AcceptTransitGatewayPeeringAttachment" | "RejectTransitGatewayPeeringAttachment" => {
                if accepter["OwnerId"] != account.as_str() || accepter["Region"] != region.as_str()
                {
                    return Err(invalid(
                        "OperationNotPermitted",
                        "Only the accepter can accept or reject the peering",
                    ));
                }
                if !pending {
                    return Err(state_error(format!("{id} is not pending acceptance")));
                }
                let state = if op.starts_with("Accept") {
                    "available"
                } else {
                    "rejected"
                };
                body["State"] = json!(state);
                body["Status"] = json!({"Code": state, "Message": state});
            }
            _ => {
                let mut out = body.clone();
                out["State"] = json!("deleting");
                reply = Some(out);
                body["State"] = json!("deleted");
                body["Status"] = json!({"Code": "deleted", "Message": "deleted"});
            }
        }
        let sides = [&requester, &accepter];
        for (n, side) in sides.iter().enumerate() {
            let s = |k: &str| side[k].as_str().unwrap_or_default();
            let parent = format!("{}/{}", s("OwnerId"), s("Region"));
            if n == 1 && parent == Self::parent(ctx).1 && sides[0]["Region"] == side["Region"] {
                continue;
            }
            if let Some(copy) =
                self.generic
                    .engine()
                    .get(&ctx.sandbox, ATTACHMENT, &format!("{parent}/{id}"))
            {
                self.save(ctx, copy, body.clone())?;
            }
        }
        if body["State"] == "available" {
            // Associations are made in the accepter's scope and then in the requester's.
            self.join_defaults(
                ctx,
                accepter["TransitGatewayId"].as_str().unwrap_or_default(),
                &id,
                false,
            )?;
            let mut there = ctx.clone();
            if let mcle_sdk::Scope::Aws { account, region } = &mut there.scope {
                *account = requester["OwnerId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                *region = requester["Region"].as_str().unwrap_or_default().to_string();
            }
            self.join_defaults(
                &there,
                requester["TransitGatewayId"].as_str().unwrap_or_default(),
                &id,
                false,
            )?;
        } else if body["State"] == "deleted" {
            self.leave_tables(ctx, &id)?;
            let mut there = ctx.clone();
            for side in sides {
                if let mcle_sdk::Scope::Aws { account, region } = &mut there.scope {
                    *account = side["OwnerId"].as_str().unwrap_or_default().to_string();
                    *region = side["Region"].as_str().unwrap_or_default().to_string();
                }
                self.leave_tables(&there, &id)?;
            }
        }
        let out = reply.unwrap_or(body);
        Ok(self.render(
            ctx,
            ATTACHMENT,
            &json!({ "TransitGatewayPeeringAttachment": out }),
        ))
    }
}
