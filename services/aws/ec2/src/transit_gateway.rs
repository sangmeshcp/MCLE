use super::{filters, matches, strings, Ec2};
use mcle_sdk::crud::CrudRecord;
use mcle_sdk::{error::ErrorKind, CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

const TGW: &str = "transit_gateway";
const ATTACHMENT: &str = "transit_gateway_vpc_attachment";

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

fn shown(mut body: Value) -> Value {
    if let Some(o) = body.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    body
}

fn dry_run(b: &Value) -> bool {
    b["DryRun"] == true
        || b["DryRun"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("true"))
}

impl Ec2 {
    fn live(&self, ctx: &RequestContext, ty: &str, id: &str) -> Result<CrudRecord, CloudError> {
        let rec = self.need(ctx, ty, id)?;
        if rec.body["State"] == "deleted" {
            let code = if ty == TGW {
                "InvalidTransitGatewayID.NotFound"
            } else {
                "InvalidTransitGatewayAttachmentID.NotFound"
            };
            return Err(super::invalid(code, &format!("{id} does not exist")));
        }
        Ok(rec)
    }

    pub(crate) fn transit_gateway(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let (account, parent) = Self::parent(ctx);
        let region = parent.rsplit('/').next().unwrap_or("us-east-1").to_string();
        if dry_run(b) {
            return Err(CloudError::new(
                ErrorKind::InvalidArgument,
                "Request would have succeeded, but DryRun flag is set.",
            )
            .with_code("DryRunOperation")
            .with_status(412));
        }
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
                    "CreationTime": self.now_iso(), "Options": opts, "Tags": Self::tags_of(input),
                });
                self.create(ctx, TGW, &id, body.clone())?;
                Ok(self.render(ctx, TGW, &json!({ "TransitGateway": body })))
            }
            "ModifyTransitGateway" => {
                let id = b["TransitGatewayId"].as_str().unwrap_or_default();
                let rec = self.live(ctx, TGW, id)?;
                let mut body = rec.body.clone();
                if let Some(d) = b.get("Description") {
                    body["Description"] = d.clone();
                }
                body["Options"] = options(body["Options"].clone(), &b["Options"]);
                default_tables(&mut body["Options"], || self.id("tgw-rtb"));
                let rec = self.save(ctx, rec, body)?;
                Ok(self.render(ctx, TGW, &json!({ "TransitGateway": rec.body })))
            }
            "DeleteTransitGateway" => {
                let id = b["TransitGatewayId"].as_str().unwrap_or_default();
                let rec = self.live(ctx, TGW, id)?;
                let mut body = rec.body.clone();
                body["State"] = json!("deleted");
                self.save(ctx, rec, body.clone())?;
                body["State"] = json!("deleting");
                Ok(self.render(ctx, TGW, &json!({ "TransitGateway": body })))
            }
            "CreateTransitGatewayVpcAttachment" => {
                let tgw = b["TransitGatewayId"].as_str().unwrap_or_default();
                let gw = self.live(ctx, TGW, tgw)?.body["Options"].clone();
                let default = |flag: &str, id: &str| {
                    if gw[flag] == "enable" {
                        gw[id].clone()
                    } else {
                        Value::Null
                    }
                };
                let vpc = b["VpcId"].as_str().unwrap_or_default();
                self.need(ctx, "vpc", vpc)?;
                let id = self.id("tgw-attach");
                let tags = input
                    .body
                    .pointer("/TagSpecifications/0/Tag")
                    .cloned()
                    .unwrap_or(json!([]));
                let body = json!({
                    "TransitGatewayAttachmentId": id, "TransitGatewayId": tgw, "VpcId": vpc,
                    "VpcOwnerId": account, "State": "available", "SubnetIds": strings(b.get("SubnetIds")),
                    "CreationTime": self.now_iso(),
                    "Options": options(json!({
                        "DnsSupport": "enable", "SecurityGroupReferencingSupport": "enable",
                        "Ipv6Support": "disable", "ApplianceModeSupport": "disable",
                    }), &b["Options"]),
                    "Tags": tags,
                    "_association": default("DefaultRouteTableAssociation", "AssociationDefaultRouteTableId"),
                    "_propagation": default("DefaultRouteTablePropagation", "PropagationDefaultRouteTableId"),
                });
                self.create(ctx, ATTACHMENT, &id, body.clone())?;
                Ok(self.render(
                    ctx,
                    ATTACHMENT,
                    &json!({ "TransitGatewayVpcAttachment": shown(body) }),
                ))
            }
            "ModifyTransitGatewayVpcAttachment" => {
                let id = b["TransitGatewayAttachmentId"].as_str().unwrap_or_default();
                let rec = self.live(ctx, ATTACHMENT, id)?;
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
                    ATTACHMENT,
                    &json!({ "TransitGatewayVpcAttachment": shown(rec.body) }),
                ))
            }
            "GetTransitGatewayRouteTableAssociations"
            | "GetTransitGatewayRouteTablePropagations" => {
                let rtb = b["TransitGatewayRouteTableId"].as_str().unwrap_or_default();
                let engine = self.generic.engine();
                let (field, member) = if op.ends_with("Associations") {
                    ("_association", "Associations")
                } else {
                    ("_propagation", "TransitGatewayRouteTablePropagations")
                };
                let known = engine
                    .list(&ctx.sandbox, TGW, &parent)
                    .into_iter()
                    .filter(|r| r.body["State"] != "deleted")
                    .any(|r| {
                        let o = &r.body["Options"];
                        o["AssociationDefaultRouteTableId"] == rtb
                            || o["PropagationDefaultRouteTableId"] == rtb
                    });
                if !known {
                    return Err(super::invalid(
                        "InvalidRouteTableID.NotFound",
                        &format!(
                            "Transit Gateway Route Table {rtb} was deleted or does not exist."
                        ),
                    ));
                }
                let state = if member == "Associations" {
                    "associated"
                } else {
                    "enabled"
                };
                let f = filters(input);
                let items: Vec<Value> = engine
                    .list(&ctx.sandbox, ATTACHMENT, &parent)
                    .into_iter()
                    .filter(|r| r.body["State"] != "deleted" && r.body[field] == rtb)
                    .map(|r| {
                        json!({
                            "TransitGatewayAttachmentId": r.body["TransitGatewayAttachmentId"],
                            "ResourceId": r.body["VpcId"], "ResourceType": "vpc", "State": state,
                        })
                    })
                    .filter(|v| matches(v, &f))
                    .collect();
                Ok(self.render(ctx, TGW, &json!({ member: items })))
            }
            _ => {
                let id = b["TransitGatewayAttachmentId"].as_str().unwrap_or_default();
                let rec = self.live(ctx, ATTACHMENT, id)?;
                let mut body = rec.body.clone();
                body["State"] = json!("deleted");
                self.save(ctx, rec, body.clone())?;
                body["State"] = json!("deleting");
                Ok(self.render(
                    ctx,
                    ATTACHMENT,
                    &json!({ "TransitGatewayVpcAttachment": shown(body) }),
                ))
            }
        }
    }
}
