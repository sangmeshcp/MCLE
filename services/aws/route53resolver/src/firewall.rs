//! DNS Firewall domain lists, rule groups, rules, their VPC associations, and the per-VPC
//! firewall and DNSSEC settings.

use crate::{error, listing, location, name_of, page, tags_of, text, Record, Resolver};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

const MAX_DOMAINS: usize = 100_000;

fn bad(message: impl Into<String>) -> CloudError {
    error("ValidationException", message)
}

fn required_name(v: &Value) -> Result<&str, CloudError> {
    name_of(v)
        .map_err(|e| bad(e.message))?
        .filter(|n| !n.is_empty())
        .ok_or_else(|| bad("Name is required"))
}

fn domains(v: &Value) -> Result<Vec<String>, CloudError> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            let name = text(d).trim_end_matches('.').to_ascii_lowercase();
            let ok = !name.is_empty()
                && name.len() <= 253
                && name.split('.').enumerate().all(|(i, l)| {
                    !l.is_empty()
                        && l.len() <= 63
                        && (l == "*" && i == 0
                            || l.chars()
                                .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)))
                });
            match ok {
                true => Ok(format!("{name}.")),
                false => Err(bad(format!("{:?} is not a domain", text(d)))),
            }
        })
        .collect()
}

/// The settings of a rule, applied to it.
fn apply_rule(rule: &mut Value, b: &Value) -> Result<(), CloudError> {
    for member in [
        "Priority",
        "Action",
        "BlockResponse",
        "BlockOverrideDomain",
        "BlockOverrideDnsType",
        "BlockOverrideTtl",
        "Name",
        "FirewallDomainRedirectionAction",
        "Qtype",
    ] {
        if !b[member].is_null() {
            rule[member] = b[member].clone();
        }
    }
    required_name(&rule["Name"])?;
    if rule["Priority"].as_i64().is_none_or(|p| p < 0) {
        return Err(bad("Priority is a positive integer"));
    }
    let action = text(&rule["Action"]).to_string();
    if !["ALLOW", "BLOCK", "ALERT"].contains(&action.as_str()) {
        return Err(bad("Action is ALLOW, BLOCK or ALERT"));
    }
    if action != "BLOCK" {
        if !b["BlockResponse"].is_null() {
            return Err(bad("BlockResponse goes with the BLOCK action"));
        }
        if let Some(o) = rule.as_object_mut() {
            o.retain(|k, _| !k.starts_with("Block"));
        }
        return Ok(());
    }
    match text(&rule["BlockResponse"]) {
        "NODATA" | "NXDOMAIN" => {
            if let Some(o) = rule.as_object_mut() {
                o.retain(|k, _| !k.starts_with("BlockOverride"));
            }
            Ok(())
        }
        "OVERRIDE" => {
            let complete = rule["BlockOverrideDomain"].is_string()
                && rule["BlockOverrideDnsType"] == "CNAME"
                && rule["BlockOverrideTtl"].is_u64();
            complete.then_some(()).ok_or_else(|| {
                bad("OVERRIDE needs BlockOverrideDomain, BlockOverrideDnsType and BlockOverrideTtl")
            })
        }
        _ => Err(bad("BLOCK needs a BlockResponse")),
    }
}

impl Resolver {
    fn domain_list(&self, ctx: &RequestContext, b: &Value) -> Result<Record, CloudError> {
        self.need(ctx, "domainlist", "Domain list", &b["FirewallDomainListId"])
    }

    fn rule_group(&self, ctx: &RequestContext, b: &Value) -> Result<Record, CloudError> {
        self.need(ctx, "rulegroup", "Rule group", &b["FirewallRuleGroupId"])
    }

    fn group_association(&self, ctx: &RequestContext, b: &Value) -> Result<Record, CloudError> {
        self.need(
            ctx,
            "groupassociation",
            "Rule group association",
            &b["FirewallRuleGroupAssociationId"],
        )
    }

    /// A new domain list, rule group or association: ID, ARN and the common members.
    fn new_view(
        &self,
        ctx: &RequestContext,
        prefix: &str,
        resource: &str,
        b: &Value,
        request: String,
    ) -> Result<(String, Value), CloudError> {
        let id = self.id(prefix);
        let now = self.now();
        let view = json!({
            "Id": id, "Arn": Self::arn(ctx, &format!("{resource}/{id}")),
            "Name": required_name(&b["Name"])?, "Status": "COMPLETE", "StatusMessage": "",
            "CreatorRequestId": request, "CreationTime": now, "ModificationTime": now,
        });
        Ok((id, view))
    }

    pub(crate) fn firewall_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Option<Result<Value, CloudError>> {
        Some(match op {
            "CreateFirewallDomainList" => self.create_domain_list(ctx, b),
            "GetFirewallDomainList" => self
                .domain_list(ctx, b)
                .map(|r| json!({ "FirewallDomainList": r.view })),
            "ListFirewallDomainLists" => {
                listing(b, "FirewallDomainLists", self.views(ctx, "domainlist"))
            }
            "UpdateFirewallDomains" => self.update_domains(ctx, b),
            "ListFirewallDomains" => self.list_domains(ctx, b),
            "DeleteFirewallDomainList" => self.delete_domain_list(ctx, b),
            "CreateFirewallRuleGroup" => self.create_rule_group(ctx, b),
            "GetFirewallRuleGroup" => self
                .rule_group(ctx, b)
                .map(|r| json!({ "FirewallRuleGroup": r.view })),
            "ListFirewallRuleGroups" => {
                listing(b, "FirewallRuleGroups", self.views(ctx, "rulegroup"))
            }
            "DeleteFirewallRuleGroup" => self.delete_rule_group(ctx, b),
            "CreateFirewallRule" => self.create_firewall_rule(ctx, b),
            "UpdateFirewallRule" => self.change_firewall_rule(ctx, b, false),
            "DeleteFirewallRule" => self.change_firewall_rule(ctx, b, true),
            "ListFirewallRules" => self.list_firewall_rules(ctx, b),
            "AssociateFirewallRuleGroup" => self.associate_group(ctx, b),
            "GetFirewallRuleGroupAssociation" => self
                .group_association(ctx, b)
                .map(|r| json!({ "FirewallRuleGroupAssociation": r.view })),
            "UpdateFirewallRuleGroupAssociation" => self.update_association(ctx, b),
            "DisassociateFirewallRuleGroup" => self.disassociate_group(ctx, b),
            "ListFirewallRuleGroupAssociations" => self.list_associations(ctx, b),
            "GetFirewallConfig" => self.setting(ctx, "FirewallConfig", b, None),
            "UpdateFirewallConfig" => self.setting(ctx, "FirewallConfig", b, Some(())),
            "ListFirewallConfigs" => {
                listing(b, "FirewallConfigs", self.views(ctx, "FirewallConfig"))
            }
            "GetResolverDnssecConfig" => self.setting(ctx, "ResolverDNSSECConfig", b, None),
            "UpdateResolverDnssecConfig" => self.setting(ctx, "ResolverDNSSECConfig", b, Some(())),
            "ListResolverDnssecConfigs" => listing(
                b,
                "ResolverDnssecConfigs",
                self.views(ctx, "ResolverDNSSECConfig"),
            ),
            _ => return None,
        })
    }

    /// The firewall or DNSSEC setting of a VPC, reading it or changing it.
    fn setting(
        &self,
        ctx: &RequestContext,
        kind: &str,
        b: &Value,
        change: Option<()>,
    ) -> Result<Value, CloudError> {
        let vpc = text(&b["ResourceId"]);
        if vpc.is_empty() {
            return Err(bad("ResourceId is required"));
        }
        let dnssec = kind == "ResolverDNSSECConfig";
        let member = match dnssec {
            true => "ValidationStatus",
            false => "FirewallFailOpen",
        };
        let mut r = self.get(ctx, kind, vpc).unwrap_or_else(|| {
            let prefix = if dnssec { "rdsc" } else { "rslvr-fc" };
            let mut view = json!({
                "Id": self.id(prefix), "ResourceId": vpc, "OwnerId": location(ctx).0,
            });
            view[member] = json!("DISABLED");
            Record {
                view,
                ..Record::default()
            }
        });
        if change.is_some() {
            let value = match dnssec {
                true => match text(&b["Validation"]) {
                    "ENABLE" => "ENABLED",
                    "DISABLE" => "DISABLED",
                    "USE_LOCAL_RESOURCE_SETTING" => "USE_LOCAL_RESOURCE_SETTING",
                    other => return Err(bad(format!("{other:?} is not a Validation"))),
                },
                false => match text(&b["FirewallFailOpen"]) {
                    v @ ("ENABLED" | "DISABLED" | "USE_LOCAL_RESOURCE_SETTING") => v,
                    other => return Err(bad(format!("{other:?} is not a FirewallFailOpen"))),
                },
            };
            r.view[member] = json!(value);
            self.put(ctx, kind, vpc, &r)?;
        }
        let mut out = serde_json::Map::new();
        out.insert(kind.into(), r.view);
        Ok(Value::Object(out))
    }

    fn create_domain_list(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let tags = tags_of(&b["Tags"])?;
        let request = self.first_use(ctx, "domainlist", b)?;
        let (id, mut view) = self.new_view(ctx, "rslvr-fdl", "firewall-domain-list", b, request)?;
        view["DomainCount"] = json!(0);
        let record = Record {
            view,
            tags,
            extra: json!([]),
        };
        self.put(ctx, "domainlist", &id, &record)?;
        Ok(json!({ "FirewallDomainList": record.view }))
    }

    fn update_domains(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut r = self.domain_list(ctx, b)?;
        let given = domains(&b["Domains"])?;
        let mut kept: std::collections::BTreeSet<String> =
            serde_json::from_value(r.extra.clone()).unwrap_or_default();
        match text(&b["Operation"]) {
            "ADD" => kept.extend(given),
            "REMOVE" => kept.retain(|d| !given.contains(d)),
            "REPLACE" => kept = given.into_iter().collect(),
            other => return Err(bad(format!("{other:?} is not a supported Operation"))),
        }
        if kept.len() > MAX_DOMAINS {
            return Err(error("LimitExceededException", "too many domains"));
        }
        r.view["DomainCount"] = json!(kept.len());
        r.view["ModificationTime"] = json!(self.now());
        r.extra = json!(kept);
        self.put(ctx, "domainlist", text(&b["FirewallDomainListId"]), &r)?;
        Ok(json!({
            "Id": r.view["Id"], "Name": r.view["Name"], "Status": "COMPLETE",
            "StatusMessage": "",
        }))
    }

    fn list_domains(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let r = self.domain_list(ctx, b)?;
        let domains: Vec<String> = serde_json::from_value(r.extra).unwrap_or_default();
        let items = domains.into_iter().map(|d| (d.clone(), d)).collect();
        let (list, next) = page(b, items)?;
        let mut out = json!({ "Domains": list });
        if !next.is_null() {
            out["NextToken"] = next;
        }
        Ok(out)
    }

    fn delete_domain_list(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let r = self.domain_list(ctx, b)?;
        let id = text(&r.view["Id"]);
        let used = self.all(ctx, "rulegroup").iter().any(|(_, g)| {
            g.extra
                .as_array()
                .into_iter()
                .flatten()
                .any(|rule| rule["FirewallDomainListId"] == id)
        });
        if used {
            return Err(error(
                "ConflictException",
                format!("the domain list {id} is used by a rule"),
            ));
        }
        self.delete(ctx, "domainlist", id);
        let mut view = r.view.clone();
        view["Status"] = json!("DELETING");
        Ok(json!({ "FirewallDomainList": view }))
    }

    fn create_rule_group(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let tags = tags_of(&b["Tags"])?;
        let request = self.first_use(ctx, "rulegroup", b)?;
        let (id, mut view) = self.new_view(ctx, "rslvr-frg", "firewall-rule-group", b, request)?;
        view["RuleCount"] = json!(0);
        view["OwnerId"] = json!(location(ctx).0);
        view["ShareStatus"] = json!("NOT_SHARED");
        let record = Record {
            view,
            tags,
            extra: json!([]),
        };
        self.put(ctx, "rulegroup", &id, &record)?;
        Ok(json!({ "FirewallRuleGroup": record.view }))
    }

    fn delete_rule_group(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let r = self.rule_group(ctx, b)?;
        let id = text(&r.view["Id"]);
        if self
            .all(ctx, "groupassociation")
            .iter()
            .any(|(_, a)| a.view["FirewallRuleGroupId"] == id)
        {
            return Err(error(
                "ConflictException",
                format!("the rule group {id} is associated with VPCs"),
            ));
        }
        self.delete(ctx, "rulegroup", id);
        let mut view = r.view.clone();
        view["Status"] = json!("DELETING");
        Ok(json!({ "FirewallRuleGroup": view }))
    }

    fn save_rules(
        &self,
        ctx: &RequestContext,
        mut group: Record,
        rules: Vec<Value>,
    ) -> Result<(), CloudError> {
        group.view["RuleCount"] = json!(rules.len());
        group.view["ModificationTime"] = json!(self.now());
        group.extra = Value::Array(rules);
        let id = text(&group.view["Id"]).to_string();
        self.put(ctx, "rulegroup", &id, &group)
    }

    fn create_firewall_rule(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let group = self.rule_group(ctx, b)?;
        for member in [
            "DnsThreatProtection",
            "FirewallRuleType",
            "ConfidenceThreshold",
        ] {
            if !b[member].is_null() {
                return Err(bad(format!("MCLE does not support {member}")));
            }
        }
        let list = self.domain_list(ctx, b)?;
        let mut rules = group.extra.as_array().cloned().unwrap_or_default();
        let now = self.now();
        let mut rule = json!({
            "FirewallRuleGroupId": group.view["Id"], "FirewallDomainListId": list.view["Id"],
            "CreatorRequestId": b["CreatorRequestId"], "CreationTime": now,
            "ModificationTime": now,
        });
        apply_rule(&mut rule, b)?;
        if rules
            .iter()
            .any(|r| r["FirewallDomainListId"] == list.view["Id"] && r["Qtype"] == rule["Qtype"])
        {
            return Err(bad("the group already has a rule for this domain list"));
        }
        if rules.iter().any(|r| r["Priority"] == rule["Priority"]) {
            return Err(bad("the group already has a rule with this priority"));
        }
        rules.push(rule.clone());
        self.save_rules(ctx, group, rules)?;
        Ok(json!({ "FirewallRule": rule }))
    }

    fn change_firewall_rule(
        &self,
        ctx: &RequestContext,
        b: &Value,
        delete: bool,
    ) -> Result<Value, CloudError> {
        let group = self.rule_group(ctx, b)?;
        let mut rules = group.extra.as_array().cloned().unwrap_or_default();
        let at = rules
            .iter()
            .position(|r| {
                r["FirewallDomainListId"] == b["FirewallDomainListId"]
                    && (b["Qtype"].is_null() || r["Qtype"] == b["Qtype"])
            })
            .ok_or_else(|| {
                crate::missing("Rule for domain list", text(&b["FirewallDomainListId"]))
            })?;
        let rule = if delete {
            rules.remove(at)
        } else {
            let mut rule = rules[at].clone();
            apply_rule(&mut rule, b)?;
            rule["ModificationTime"] = json!(self.now());
            if rules
                .iter()
                .enumerate()
                .any(|(i, r)| i != at && r["Priority"] == rule["Priority"])
            {
                return Err(bad("the group already has a rule with this priority"));
            }
            rules[at] = rule.clone();
            rule
        };
        self.save_rules(ctx, group, rules)?;
        Ok(json!({ "FirewallRule": rule }))
    }

    fn list_firewall_rules(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let group = self.rule_group(ctx, b)?;
        let mut rules = group.extra.as_array().cloned().unwrap_or_default();
        rules.retain(|r| {
            (b["Priority"].is_null() || r["Priority"] == b["Priority"])
                && (b["Action"].is_null() || r["Action"] == b["Action"])
        });
        let items: std::collections::BTreeMap<String, Value> = rules
            .into_iter()
            .map(|r| (format!("{:010}", r["Priority"].as_i64().unwrap_or(0)), r))
            .collect();
        let (list, next) = page(b, items.into_iter().collect())?;
        let mut out = json!({ "FirewallRules": list });
        if !next.is_null() {
            out["NextToken"] = next;
        }
        Ok(out)
    }

    /// Priorities and rule groups are each unique among the associations of a VPC.
    fn check_association(&self, ctx: &RequestContext, view: &Value) -> Result<(), CloudError> {
        if view["Priority"]
            .as_i64()
            .is_none_or(|p| !(101..9900).contains(&p))
        {
            return Err(bad("Priority is from 101 to 9899"));
        }
        let clash = self.all(ctx, "groupassociation").iter().any(|(_, a)| {
            a.view["Id"] != view["Id"]
                && a.view["VpcId"] == view["VpcId"]
                && (a.view["Priority"] == view["Priority"]
                    || a.view["FirewallRuleGroupId"] == view["FirewallRuleGroupId"])
        });
        match clash {
            true => Err(error(
                "ConflictException",
                "the VPC already has this rule group or this priority",
            )),
            false => Ok(()),
        }
    }

    fn associate_group(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let group = self.rule_group(ctx, b)?;
        let vpc = text(&b["VpcId"]);
        if vpc.is_empty() {
            return Err(bad("VpcId is required"));
        }
        let tags = tags_of(&b["Tags"])?;
        let request = self.first_use(ctx, "groupassociation", b)?;
        let (id, mut view) = self.new_view(
            ctx,
            "rslvr-frgassoc",
            "firewall-rule-group-association",
            b,
            request,
        )?;
        view["FirewallRuleGroupId"] = group.view["Id"].clone();
        view["VpcId"] = json!(vpc);
        view["Priority"] = b["Priority"].clone();
        view["MutationProtection"] = json!(b["MutationProtection"].as_str().unwrap_or("DISABLED"));
        self.check_association(ctx, &view)?;
        let record = Record {
            view,
            tags,
            extra: Value::Null,
        };
        self.put(ctx, "groupassociation", &id, &record)?;
        Ok(json!({ "FirewallRuleGroupAssociation": record.view }))
    }

    fn update_association(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut r = self.group_association(ctx, b)?;
        if r.view["MutationProtection"] == "ENABLED" && b["MutationProtection"] != "DISABLED" {
            return Err(error(
                "ConflictException",
                "mutation protection is enabled on the association",
            ));
        }
        for member in ["Priority", "MutationProtection", "Name"] {
            if !b[member].is_null() {
                r.view[member] = b[member].clone();
            }
        }
        required_name(&r.view["Name"])?;
        self.check_association(ctx, &r.view)?;
        r.view["ModificationTime"] = json!(self.now());
        self.put(
            ctx,
            "groupassociation",
            text(&b["FirewallRuleGroupAssociationId"]),
            &r,
        )?;
        Ok(json!({ "FirewallRuleGroupAssociation": r.view }))
    }

    fn disassociate_group(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let r = self.group_association(ctx, b)?;
        if r.view["MutationProtection"] == "ENABLED" {
            return Err(error(
                "ConflictException",
                "mutation protection is enabled on the association",
            ));
        }
        self.delete(ctx, "groupassociation", text(&r.view["Id"]));
        let mut view = r.view.clone();
        view["Status"] = json!("DELETING");
        Ok(json!({ "FirewallRuleGroupAssociation": view }))
    }

    fn list_associations(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut items = self.views(ctx, "groupassociation");
        items.retain(|(_, v)| {
            ["FirewallRuleGroupId", "VpcId", "Priority", "Status"]
                .iter()
                .all(|m| b[*m].is_null() || v[*m] == b[*m])
        });
        listing(b, "FirewallRuleGroupAssociations", items)
    }
}
