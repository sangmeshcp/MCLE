//! Resolver rules and the VPCs they are associated with.

use crate::{error, invalid, listing, location, name_of, tags_of, text, Record, Resolver};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};
use std::net::{Ipv4Addr, Ipv6Addr};

fn domain(v: &Value) -> Result<String, CloudError> {
    let name = text(v).trim_end_matches('.').to_ascii_lowercase();
    let ok = name.len() <= 255
        && !text(v).is_empty()
        && (name.is_empty()
            || name.split('.').all(|l| {
                !l.is_empty()
                    && l.len() <= 63
                    && l.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_*".contains(c))
            }));
    match ok {
        true => Ok(format!("{name}.")),
        false => Err(invalid(format!("{:?} is not a domain name", text(v)))),
    }
}

fn targets(v: &Value) -> Result<Vec<Value>, CloudError> {
    let mut out = Vec::new();
    for t in v.as_array().into_iter().flatten() {
        let mut kept = t.clone();
        match (t["Ip"].as_str(), t["Ipv6"].as_str()) {
            (Some(ip), None) if ip.parse::<Ipv4Addr>().is_ok() => {}
            (None, Some(ip)) if ip.parse::<Ipv6Addr>().is_ok() => {}
            _ => return Err(invalid("a target needs one valid Ip or Ipv6 address")),
        }
        kept["Port"] = json!(t["Port"].as_u64().unwrap_or(53));
        kept["Protocol"] = json!(t["Protocol"].as_str().unwrap_or("Do53"));
        out.push(kept);
    }
    Ok(out)
}

impl Resolver {
    fn rule(&self, ctx: &RequestContext, b: &Value) -> Result<Record, CloudError> {
        self.need(ctx, "rule", "Resolver rule", &b["ResolverRuleId"])
    }

    fn outbound(&self, ctx: &RequestContext, id: &Value) -> Result<(), CloudError> {
        let endpoint = self.need(ctx, "endpoint", "Resolver endpoint", id)?;
        match endpoint.view["Direction"] == "OUTBOUND" {
            true => Ok(()),
            false => Err(invalid("a rule needs an outbound endpoint")),
        }
    }

    pub(crate) fn rule_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Option<Result<Value, CloudError>> {
        Some(match op {
            "CreateResolverRule" => self.create_rule(ctx, b),
            "GetResolverRule" => self.rule(ctx, b).map(|r| json!({ "ResolverRule": r.view })),
            "ListResolverRules" => listing(b, "ResolverRules", self.views(ctx, "rule")),
            "UpdateResolverRule" => self.update_rule(ctx, b),
            "DeleteResolverRule" => self.delete_rule(ctx, b),
            "AssociateResolverRule" => self.associate_rule(ctx, b),
            "DisassociateResolverRule" => self.disassociate_rule(ctx, b),
            "GetResolverRuleAssociation" => self
                .need(
                    ctx,
                    "ruleassociation",
                    "Resolver rule association",
                    &b["ResolverRuleAssociationId"],
                )
                .map(|r| json!({ "ResolverRuleAssociation": r.view })),
            "ListResolverRuleAssociations" => listing(
                b,
                "ResolverRuleAssociations",
                self.views(ctx, "ruleassociation"),
            ),
            _ => return None,
        })
    }

    fn create_rule(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let kind = text(&b["RuleType"]);
        if !["FORWARD", "SYSTEM", "DELEGATE"].contains(&kind) {
            return Err(invalid("RuleType is FORWARD, SYSTEM or DELEGATE"));
        }
        let domain_name = match kind {
            "DELEGATE" if b["DomainName"].is_null() => None,
            _ => Some(domain(&b["DomainName"])?),
        };
        let ips = targets(&b["TargetIps"])?;
        let endpoint = &b["ResolverEndpointId"];
        match kind {
            "FORWARD" if ips.is_empty() || endpoint.is_null() => {
                return Err(invalid(
                    "a FORWARD rule needs TargetIps and ResolverEndpointId",
                ))
            }
            "SYSTEM" if !ips.is_empty() || !endpoint.is_null() => {
                return Err(invalid(
                    "a SYSTEM rule takes neither TargetIps nor ResolverEndpointId",
                ))
            }
            _ => {}
        }
        if !endpoint.is_null() {
            self.outbound(ctx, endpoint)?;
        }
        let name = name_of(&b["Name"])?;
        let tags = tags_of(&b["Tags"])?;
        let request = self.first_use(ctx, "rule", b)?;
        let id = self.id("rslvr-rr");
        let now = self.now();
        let mut view = json!({
            "Id": id, "Arn": Self::arn(ctx, &format!("resolver-rule/{id}")),
            "CreatorRequestId": request, "RuleType": kind, "Status": "COMPLETE",
            "StatusMessage": "Successfully created Resolver Rule.", "OwnerId": location(ctx).0,
            "ShareStatus": "NOT_SHARED", "CreationTime": now, "ModificationTime": now,
        });
        if let Some(d) = domain_name {
            view["DomainName"] = json!(d);
        }
        if let Some(n) = name {
            view["Name"] = json!(n);
        }
        if !ips.is_empty() {
            view["TargetIps"] = Value::Array(ips);
        }
        for member in ["ResolverEndpointId", "DelegationRecord"] {
            if !b[member].is_null() {
                view[member] = b[member].clone();
            }
        }
        let record = Record {
            view,
            tags,
            extra: Value::Null,
        };
        self.put(ctx, "rule", &id, &record)?;
        Ok(json!({ "ResolverRule": record.view }))
    }

    fn update_rule(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut r = self.rule(ctx, b)?;
        let config = &b["Config"];
        if let Some(n) = name_of(&config["Name"])? {
            r.view["Name"] = json!(n);
        }
        let ips = targets(&config["TargetIps"])?;
        let endpoint = &config["ResolverEndpointId"];
        if (!ips.is_empty() || !endpoint.is_null()) && r.view["RuleType"] != "FORWARD" {
            return Err(invalid("only a FORWARD rule has targets and an endpoint"));
        }
        if !endpoint.is_null() {
            self.outbound(ctx, endpoint)?;
            r.view["ResolverEndpointId"] = endpoint.clone();
        }
        if !ips.is_empty() {
            r.view["TargetIps"] = Value::Array(ips);
        }
        r.view["ModificationTime"] = json!(self.now());
        self.put(ctx, "rule", text(&b["ResolverRuleId"]), &r)?;
        Ok(json!({ "ResolverRule": r.view }))
    }

    fn delete_rule(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let r = self.rule(ctx, b)?;
        let id = text(&r.view["Id"]);
        if self
            .all(ctx, "ruleassociation")
            .iter()
            .any(|(_, a)| a.view["ResolverRuleId"] == id)
        {
            return Err(error(
                "ResourceInUseException",
                format!("the rule {id} is associated with VPCs"),
            ));
        }
        self.delete(ctx, "rule", id);
        let mut view = r.view.clone();
        view["Status"] = json!("DELETING");
        Ok(json!({ "ResolverRule": view }))
    }

    fn associate_rule(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let rule = self.rule(ctx, b)?;
        let vpc = text(&b["VPCId"]);
        if vpc.is_empty() {
            return Err(invalid("VPCId is required"));
        }
        let name = name_of(&b["Name"])?;
        let domain_name = &rule.view["DomainName"];
        // One rule for a domain name to a VPC.
        for (_, a) in self.all(ctx, "ruleassociation") {
            let other = self.get(ctx, "rule", text(&a.view["ResolverRuleId"]));
            if a.view["VPCId"] == vpc && other.is_some_and(|o| &o.view["DomainName"] == domain_name)
            {
                return Err(error(
                    "ResourceExistsException",
                    format!("a rule for this domain is already associated with {vpc}"),
                ));
            }
        }
        let id = self.id("rslvr-rrassoc");
        let mut view = json!({
            "Id": id, "ResolverRuleId": rule.view["Id"], "VPCId": vpc, "Status": "COMPLETE",
            "StatusMessage": "",
        });
        if let Some(n) = name {
            view["Name"] = json!(n);
        }
        let record = Record {
            view,
            ..Record::default()
        };
        self.put(ctx, "ruleassociation", &id, &record)?;
        Ok(json!({ "ResolverRuleAssociation": record.view }))
    }

    fn disassociate_rule(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let rule = text(&b["ResolverRuleId"]);
        let (id, r) = self
            .all(ctx, "ruleassociation")
            .into_iter()
            .find(|(_, a)| a.view["ResolverRuleId"] == rule && a.view["VPCId"] == b["VPCId"])
            .ok_or_else(|| crate::missing("Resolver rule association for rule", rule))?;
        self.delete(ctx, "ruleassociation", &id);
        let mut view = r.view;
        view["Status"] = json!("DELETING");
        Ok(json!({ "ResolverRuleAssociation": view }))
    }
}
