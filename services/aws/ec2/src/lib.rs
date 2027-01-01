#![forbid(unsafe_code)]
#![recursion_limit = "256"]

mod addressing;
mod common;
mod endpoint_service;
#[path = "../gen/mod.rs"]
pub mod gen;
mod images;
mod instances;
mod interfaces;
mod launch_template;
mod misc;
mod network;
mod spot;
mod transit_gateway;
mod volumes;
mod vpc_endpoint;
mod vpn;

use mcle_cloud_aws::{query, xml};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudResult;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, CrudResource, CrudShaper, CrudTarget, CrudVerb, Host,
    OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable, Scope, ServiceFacade,
    ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// EC2 networking on the generic CRUD engine: filtered `Describe*` lists, tags on any
/// resource, VPC attributes, and the default route table / network ACL / security group every
/// VPC gets.
pub struct Ec2 {
    generic: GenericCrudFacade,
    shaper: Arc<dyn CrudShaper>,
    host: Host,
    /// Held for a whole operation: most read records, change them and write them back, and
    /// Terraform changes the parts of one VPC at the same time.
    turn: tokio::sync::Mutex<()>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Ec2 {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper.clone(),
        ),
        shaper,
        host: host.clone(),
        turn: tokio::sync::Mutex::new(()),
    })
}

fn resource(ty: &str) -> Option<&'static CrudResource> {
    gen::CRUD_RESOURCES.iter().find(|r| r.type_name == ty)
}

/// `vpc-id` → `VpcId`.
fn pascal(s: &str) -> String {
    s.split('-')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect::<String>())
                .unwrap_or_default()
        })
        .collect()
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Values at a dotted filter path (`association.main` → `Associations[].Main`), arrays flattened.
fn values_at(body: &Value, path: &[String]) -> Vec<String> {
    let Some((head, rest)) = path.split_first() else {
        return scalar(body).into_iter().collect();
    };
    let next = [
        head.clone(),
        format!("{head}s"),
        format!("{head}Set"),
        format!("Is{head}"),
    ]
    .iter()
    .find_map(|k| body.get(k))
    .cloned();
    match next {
        Some(Value::Array(items)) => items.iter().flat_map(|i| values_at(i, rest)).collect(),
        Some(v) => values_at(&v, rest),
        None => vec![],
    }
}

/// EC2 `Filter.N` semantics: every filter must match; any of a filter's values matches.
fn matches(body: &Value, filters: &[(String, Vec<String>)]) -> bool {
    filters.iter().all(|(name, wanted)| {
        let have: Vec<String> = if let Some(key) = name.strip_prefix("tag:") {
            body["Tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|t| t["Key"] == key)
                .filter_map(|t| scalar(&t["Value"]))
                .collect()
        } else if name == "tag-key" {
            body["Tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| scalar(&t["Key"]))
                .collect()
        } else {
            let path: Vec<String> = name
                .split('.')
                .map(|s| {
                    if s == "default" {
                        "IsDefault".into()
                    } else {
                        pascal(s)
                    }
                })
                .collect();
            values_at(body, &path)
        };
        have.iter().any(|h| wanted.iter().any(|w| glob(w, h)))
    })
}

/// `*` stands for any text and `?` for one character.
fn glob(pattern: &str, value: &str) -> bool {
    let (p, v): (Vec<char>, Vec<char>) = (pattern.chars().collect(), value.chars().collect());
    let (mut i, mut j) = (0, 0);
    let mut star = None;
    while j < v.len() {
        if p.get(i) == Some(&'*') {
            star = Some((i, j));
            i += 1;
        } else if p.get(i).is_some_and(|c| *c == '?' || *c == v[j]) {
            i += 1;
            j += 1;
        } else if let Some((at, taken)) = star {
            i = at + 1;
            j = taken + 1;
            star = Some((at, j));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

fn strings(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a.iter().filter_map(scalar).collect(),
        Some(v) => scalar(v).into_iter().collect(),
        None => vec![],
    }
}

fn filters(input: &OpInput) -> Vec<(String, Vec<String>)> {
    let list = match input.body.get("Filter") {
        Some(Value::Array(a)) => a.clone(),
        Some(o @ Value::Object(_)) => vec![o.clone()],
        _ => vec![],
    };
    list.iter()
        .filter_map(|f| Some((f["Name"].as_str()?.to_string(), strings(f.get("Value")))))
        .collect()
}

fn invalid(code: &str, msg: &str) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code(code)
}

impl Ec2 {
    fn parent(ctx: &RequestContext) -> (String, String) {
        match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), format!("{account}/{region}")),
            _ => ("000000000000".into(), "000000000000/us-east-1".into()),
        }
    }

    fn id(&self, prefix: &str) -> String {
        format!("{prefix}-{}", self.host.ids.alnum(17).to_ascii_lowercase())
    }

    fn get(&self, ctx: &RequestContext, ty: &str, id: &str) -> Option<CrudRecord> {
        self.generic
            .engine()
            .get(&ctx.sandbox, ty, &format!("{}/{id}", Self::parent(ctx).1))
    }

    fn save(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        body: Value,
    ) -> Result<CrudRecord, CloudError> {
        self.generic.engine().replace(&ctx.sandbox, rec, body)
    }

    fn create(
        &self,
        ctx: &RequestContext,
        ty: &str,
        id: &str,
        body: Value,
    ) -> Result<(), CloudError> {
        let parent = Self::parent(ctx).1;
        let t = CrudTarget {
            id: format!("{parent}/{id}"),
            name: id.to_string(),
            parent,
        };
        self.generic
            .engine()
            .create(&ctx.sandbox, ty, &t, body)
            .map(|_| ())
    }

    /// Any taggable record with EC2 id `id`.
    fn find_any(&self, ctx: &RequestContext, id: &str) -> Option<CrudRecord> {
        gen::CRUD_RESOURCES
            .iter()
            .find_map(|r| self.get(ctx, r.type_name, id))
    }

    fn render(&self, ctx: &RequestContext, ty: &str, value: &Value) -> OpOutput {
        let res = resource(ty);
        let hint = |k: &str| res.and_then(|r| r.hint(k));
        let style = xml::Style {
            default_item: "item",
            hint: &hint,
            rename: xml::lower_first,
            wire: false,
        };
        query::render_ec2(
            &ctx.op,
            hint("xml.ns").unwrap_or(""),
            &ctx.request_id,
            value,
            &style,
        )
    }

    fn list(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        ty: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let res = resource(ty).ok_or_else(|| CloudError::internal("undeclared resource"))?;
        let mut recs = self
            .generic
            .engine()
            .list(&ctx.sandbox, ty, &Self::parent(ctx).1);
        if let Some((input_key, field)) = res
            .hint(&format!("list_ids.{}", meta.name))
            .and_then(|h| h.split_once('='))
        {
            let ids = strings(input.body.get(input_key));
            if !ids.is_empty() {
                if let Some(missing) = ids
                    .iter()
                    .find(|i| !recs.iter().any(|r| r.body[field] == i.as_str()))
                {
                    return Err(CloudError::not_found(format!(
                        "The {ty} ID '{missing}' does not exist"
                    ))
                    .with_code(res.hint("not_found_code").unwrap_or("NotFound")));
                }
                recs.retain(|r| ids.iter().any(|i| r.body[field] == i.as_str()));
            }
        }
        let mut f = filters(input);
        if ty == "vpc_peering_connection" {
            for (name, _) in &mut f {
                if name == "status-code" {
                    *name = "status.code".into();
                }
            }
        }
        if ty == "network_acl" {
            for (name, _) in &mut f {
                *name = match name.as_str() {
                    "entry.cidr" => "entries.cidr-block".into(),
                    "entry.ipv6-cidr" => "entries.ipv6-cidr-block".into(),
                    "association.association-id" => "association.network-acl-association-id".into(),
                    n => match n.strip_prefix("entry.") {
                        Some(rest) => format!("entries.{rest}"),
                        None => continue,
                    },
                };
            }
        }
        if ty == "volume" {
            for (name, _) in &mut f {
                if name == "status" {
                    *name = "state".into();
                }
            }
        }
        recs.retain(|r| matches(&r.body, &f));
        self.shaper
            .render(ctx, res, CrudVerb::List, CrudResult::Many(&recs))
    }

    /// Creates the default route table, network ACL and security group of a new VPC.
    fn vpc_defaults(&self, ctx: &RequestContext) -> Result<(), CloudError> {
        let (account, parent) = Self::parent(ctx);
        for vpc in self.generic.engine().list(&ctx.sandbox, "vpc", &parent) {
            if vpc.body.get("_defaults").is_some() {
                continue;
            }
            let vpc_id = vpc.name.clone();
            let cidr = vpc.body["CidrBlock"].clone();
            let (rtb, acl, sg) = (self.id("rtb"), self.id("acl"), self.id("sg"));
            self.create(ctx, "route_table", &rtb, json!({
                "RouteTableId": rtb, "VpcId": vpc_id, "OwnerId": account, "Tags": [], "PropagatingVgws": [],
                "Associations": [{"Main": true, "RouteTableAssociationId": self.id("rtbassoc"), "RouteTableId": rtb, "AssociationState": {"State": "associated"}}],
                "Routes": [{"DestinationCidrBlock": cidr, "GatewayId": "local", "State": "active", "Origin": "CreateRouteTable"}],
            }))?;
            let entry = |n: i64, egress: bool, action: &str| json!({"RuleNumber": n, "Protocol": "-1", "RuleAction": action, "Egress": egress, "CidrBlock": "0.0.0.0/0"});
            self.create(ctx, "network_acl", &acl, json!({
                "NetworkAclId": acl, "VpcId": vpc_id, "IsDefault": true, "OwnerId": account, "Tags": [], "Associations": [],
                "Entries": [entry(100, false, "allow"), entry(32767, false, "deny"), entry(100, true, "allow"), entry(32767, true, "deny")],
            }))?;
            self.create(ctx, "security_group", &sg, json!({
                "GroupId": sg, "GroupName": "default", "Description": "default VPC security group", "VpcId": vpc_id, "OwnerId": account, "Tags": [],
                "SecurityGroupArn": format!("arn:aws:ec2:{}:{account}:security-group/{sg}", parent.rsplit('/').next().unwrap_or_default()),
                "IpPermissions": [{"IpProtocol": "-1", "UserIdGroupPairs": [{"GroupId": sg, "UserId": account}], "IpRanges": [], "Ipv6Ranges": [], "PrefixListIds": []}],
                "IpPermissionsEgress": [{"IpProtocol": "-1", "IpRanges": [{"CidrIp": "0.0.0.0/0"}], "UserIdGroupPairs": [], "Ipv6Ranges": [], "PrefixListIds": []}],
            }))?;
            let mut body = vpc.body.clone();
            body["_defaults"] =
                json!({"route_table": rtb, "network_acl": acl, "security_group": sg});
            body["CidrBlockAssociationSet"] = json!([{"AssociationId": self.id("vpc-cidr-assoc"), "CidrBlock": cidr, "CidrBlockState": {"State": "associated"}}]);
            self.save(ctx, vpc, body)?;
        }
        Ok(())
    }

    /// Fails while non-default resources still reference the VPC; removes its defaults.
    fn delete_vpc_dependents(&self, ctx: &RequestContext, vpc_id: &str) -> Result<(), CloudError> {
        let Some(vpc) = self.get(ctx, "vpc", vpc_id) else {
            return Ok(());
        };
        if self.has_vpn_gateway(ctx, vpc_id) {
            return Err(CloudError::new(
                ErrorKind::Conflict,
                format!("The vpc '{vpc_id}' has dependencies and cannot be deleted."),
            )
            .with_code("DependencyViolation"));
        }
        let defaults = vpc.body["_defaults"].clone();
        let parent = Self::parent(ctx).1;
        for r in gen::CRUD_RESOURCES.iter().filter(|r| r.type_name != "vpc") {
            for rec in self
                .generic
                .engine()
                .list(&ctx.sandbox, r.type_name, &parent)
            {
                let is_default = defaults
                    .get(r.type_name)
                    .is_some_and(|d| *d == rec.name.as_str());
                let terminated = rec.body.pointer("/State/Name") == Some(&json!("terminated"))
                    || rec.body["State"] == "deleted";
                let attached = r.type_name == "egress_only_internet_gateway"
                    && rec.body["Attachments"][0]["VpcId"] == vpc_id;
                if attached || (rec.body["VpcId"] == vpc_id && !is_default && !terminated) {
                    return Err(CloudError::new(
                        ErrorKind::Conflict,
                        format!("The vpc '{vpc_id}' has dependencies and cannot be deleted."),
                    )
                    .with_code("DependencyViolation"));
                }
            }
        }
        for (ty, id) in defaults.as_object().into_iter().flatten() {
            if let Some(id) = id.as_str() {
                self.generic
                    .engine()
                    .delete(&ctx.sandbox, ty, &format!("{parent}/{id}"));
            }
        }
        Ok(())
    }

    fn need(&self, ctx: &RequestContext, ty: &str, id: &str) -> Result<CrudRecord, CloudError> {
        self.get(ctx, ty, id).ok_or_else(|| {
            let code = resource(ty)
                .and_then(|r| r.hint("not_found_code"))
                .unwrap_or("NotFound");
            CloudError::not_found(format!(
                "The {} ID '{id}' does not exist",
                ty.replace('_', " ")
            ))
            .with_code(code)
        })
    }

    fn tags_of(input: &OpInput) -> Value {
        input
            .body
            .pointer("/TagSpecification/0/Tag")
            .cloned()
            .unwrap_or(json!([]))
    }

    /// The tags `TagSpecification` gives resources of one type.
    fn tags_for(input: &OpInput, kind: &str) -> Value {
        let specs = match &input.body["TagSpecification"] {
            Value::Array(a) => a.clone(),
            v @ Value::Object(_) => vec![v.clone()],
            _ => vec![],
        };
        specs
            .iter()
            .find(|s| s["ResourceType"] == kind)
            .and_then(|s| s.get("Tag").cloned())
            .unwrap_or(json!([]))
    }

    /// Rules of `group` (records), creating them from the group's permissions on first use.
    fn rules(
        &self,
        ctx: &RequestContext,
        group: &CrudRecord,
    ) -> Result<Vec<CrudRecord>, CloudError> {
        let parent = Self::parent(ctx).1;
        let gid = group.name.as_str();
        let existing: Vec<CrudRecord> = self
            .generic
            .engine()
            .list(&ctx.sandbox, "security_group_rule", &parent)
            .into_iter()
            .filter(|r| r.body["GroupId"] == gid)
            .collect();
        if !existing.is_empty() || group.body.get("_rules").is_some() {
            return Ok(existing);
        }
        for (egress, key) in [(false, "IpPermissions"), (true, "IpPermissionsEgress")] {
            for perm in group.body[key].as_array().cloned().unwrap_or_default() {
                for rule in Self::split(gid, &group.body["OwnerId"], egress, &perm) {
                    let id = self.id("sgr");
                    let mut rule = rule;
                    rule["SecurityGroupRuleId"] = json!(id);
                    self.create(ctx, "security_group_rule", &id, rule)?;
                }
            }
        }
        let mut body = group.body.clone();
        body["_rules"] = json!(true);
        self.save(ctx, group.clone(), body)?;
        Ok(self
            .generic
            .engine()
            .list(&ctx.sandbox, "security_group_rule", &parent)
            .into_iter()
            .filter(|r| r.body["GroupId"] == gid)
            .collect())
    }

    /// One rule per source in an IpPermission.
    fn split(gid: &str, owner: &Value, egress: bool, perm: &Value) -> Vec<Value> {
        // Ports don't apply to "all protocols" (-1); clients send 0 or omit them.
        let proto = match perm["IpProtocol"].as_str().unwrap_or("-1") {
            "all" => "-1",
            p => p,
        };
        let ports = |k: &str| {
            if proto == "-1" {
                -1
            } else {
                perm.get(k)
                    .and_then(scalar)
                    .and_then(|v| v.parse::<i64>().ok())
                    .unwrap_or(-1)
            }
        };
        let base = json!({
            "GroupId": gid, "GroupOwnerId": owner, "IsEgress": egress,
            "IpProtocol": proto,
            "FromPort": ports("FromPort"),
            "ToPort": ports("ToPort"),
            "Tags": [],
        });
        let list = |k: &str| match perm.get(k) {
            Some(Value::Array(a)) => a.clone(),
            Some(o @ Value::Object(_)) => vec![o.clone()],
            _ => vec![],
        };
        let mut out = Vec::new();
        let mut with = |k: &str, v: Value, d: &Value| {
            let mut r = base.clone();
            r[k] = v;
            if let Some(d) = d.as_str() {
                r["Description"] = json!(d);
            }
            out.push(r);
        };
        for r in list("IpRanges") {
            with("CidrIpv4", r["CidrIp"].clone(), &r["Description"]);
        }
        for r in list("Ipv6Ranges") {
            with("CidrIpv6", r["CidrIpv6"].clone(), &r["Description"]);
        }
        for r in list("PrefixListIds") {
            with("PrefixListId", r["PrefixListId"].clone(), &r["Description"]);
        }
        for r in list("UserIdGroupPairs").into_iter().chain(list("Groups")) {
            with(
                "ReferencedGroupInfo",
                json!({"GroupId": r["GroupId"], "UserId": r.get("UserId").cloned().unwrap_or(owner.clone())}),
                &r["Description"],
            );
        }
        out
    }

    fn same_rule(a: &Value, b: &Value) -> bool {
        [
            "IsEgress",
            "IpProtocol",
            "FromPort",
            "ToPort",
            "CidrIpv4",
            "CidrIpv6",
            "PrefixListId",
        ]
        .iter()
        .all(|k| a.get(*k) == b.get(*k))
            && a.pointer("/ReferencedGroupInfo/GroupId")
                == b.pointer("/ReferencedGroupInfo/GroupId")
    }

    /// Recomputes a group's IpPermissions/IpPermissionsEgress from its rules.
    fn rebuild(&self, ctx: &RequestContext, group: CrudRecord) -> Result<(), CloudError> {
        let group = self.need(ctx, "security_group", &group.name)?;
        let parent = Self::parent(ctx).1;
        let rules: Vec<CrudRecord> = self
            .generic
            .engine()
            .list(&ctx.sandbox, "security_group_rule", &parent)
            .into_iter()
            .filter(|r| r.body["GroupId"] == group.name.as_str())
            .collect();
        let mut body = group.body.clone();
        for (egress, key) in [(false, "IpPermissions"), (true, "IpPermissionsEgress")] {
            let mut perms: Vec<Value> = Vec::new();
            for r in rules
                .iter()
                .map(|r| &r.body)
                .filter(|r| r["IsEgress"] == egress)
            {
                let idx = perms.iter().position(|p| {
                    p["IpProtocol"] == r["IpProtocol"]
                        && p["FromPort"] == r["FromPort"]
                        && p["ToPort"] == r["ToPort"]
                });
                let idx = idx.unwrap_or_else(|| {
                    let mut p = json!({"IpProtocol": r["IpProtocol"], "IpRanges": [], "Ipv6Ranges": [], "PrefixListIds": [], "UserIdGroupPairs": []});
                    if r["IpProtocol"] != "-1" {
                        p["FromPort"] = r["FromPort"].clone();
                        p["ToPort"] = r["ToPort"].clone();
                    }
                    perms.push(p);
                    perms.len() - 1
                });
                let desc = |mut v: Value| {
                    if let Some(d) = r.get("Description") {
                        v["Description"] = d.clone();
                    }
                    v
                };
                let (list, item) = if let Some(c) = r.get("CidrIpv4") {
                    ("IpRanges", desc(json!({"CidrIp": c})))
                } else if let Some(c) = r.get("CidrIpv6") {
                    ("Ipv6Ranges", desc(json!({"CidrIpv6": c})))
                } else if let Some(c) = r.get("PrefixListId") {
                    ("PrefixListIds", desc(json!({"PrefixListId": c})))
                } else {
                    ("UserIdGroupPairs", desc(r["ReferencedGroupInfo"].clone()))
                };
                if let Some(a) = perms[idx][list].as_array_mut() {
                    a.push(item);
                }
            }
            body[key] = json!(perms);
        }
        body["_rules"] = json!(true);
        self.save(ctx, group, body)?;
        Ok(())
    }

    fn sg_change(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let gid = input.body["GroupId"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let group = self.need(ctx, "security_group", &gid)?;
        let egress = op.ends_with("Egress");
        let mut wanted = Vec::new();
        let perms = match input.body.get("IpPermissions") {
            Some(Value::Array(a)) => a.clone(),
            Some(o @ Value::Object(_)) => vec![o.clone()],
            _ => vec![],
        };
        for p in &perms {
            wanted.extend(Self::split(&gid, &group.body["OwnerId"], egress, p));
        }
        let existing = self.rules(ctx, &group)?;
        let mut created = Vec::new();
        for w in wanted {
            let found = existing.iter().find(|e| Self::same_rule(&e.body, &w));
            if op.starts_with("Authorize") {
                if found.is_some() {
                    return Err(invalid(
                        "InvalidPermission.Duplicate",
                        "the specified rule already exists",
                    ));
                }
                let id = self.id("sgr");
                let mut rule = w;
                rule["SecurityGroupRuleId"] = json!(id);
                self.create(ctx, "security_group_rule", &id, rule.clone())?;
                created.push(rule);
            } else {
                let f = found.ok_or_else(|| {
                    invalid(
                        "InvalidPermission.NotFound",
                        "The specified rule does not exist in this security group.",
                    )
                })?;
                self.generic
                    .engine()
                    .delete(&ctx.sandbox, "security_group_rule", &f.id);
            }
        }
        self.rebuild(ctx, group)?;
        Ok(self.render(
            ctx,
            "security_group",
            &if op.starts_with("Authorize") {
                json!({"Return": true, "SecurityGroupRules": created})
            } else {
                json!({"Return": true})
            },
        ))
    }

    /// The operations of the VPN, addressing, spot, endpoint service and miscellaneous modules.
    fn extended(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Option<OpOutput>, CloudError> {
        let out = match op {
            "CreateVpnGateway"
            | "DescribeVpnGateways"
            | "DeleteVpnGateway"
            | "AttachVpnGateway"
            | "DetachVpnGateway"
            | "CreateCustomerGateway"
            | "DescribeCustomerGateways"
            | "DeleteCustomerGateway"
            | "CreateVpnConnection"
            | "DescribeVpnConnections"
            | "DeleteVpnConnection" => {
                common::dry_run(input)?;
                self.vpn(ctx, op, input)?
            }
            "AssociateVpcCidrBlock"
            | "DisassociateVpcCidrBlock"
            | "AssociateSubnetCidrBlock"
            | "DisassociateSubnetCidrBlock"
            | "CreateSubnetCidrReservation"
            | "GetSubnetCidrReservations"
            | "DeleteSubnetCidrReservation"
            | "AssignPrivateIpAddresses"
            | "UnassignPrivateIpAddresses"
            | "AssignIpv6Addresses"
            | "UnassignIpv6Addresses"
            | "ModifyVpcTenancy"
            | "CreateDefaultVpc"
            | "CreateDefaultSubnet" => {
                common::dry_run(input)?;
                self.addressing(ctx, op, input)?
            }
            "RequestSpotInstances"
            | "DescribeSpotInstanceRequests"
            | "CancelSpotInstanceRequests"
            | "DescribeSpotPriceHistory"
            | "CreateSpotDatafeedSubscription"
            | "DescribeSpotDatafeedSubscription"
            | "DeleteSpotDatafeedSubscription"
            | "RequestSpotFleet"
            | "DescribeSpotFleetRequests"
            | "DescribeSpotFleetInstances"
            | "ModifySpotFleetRequest"
            | "CancelSpotFleetRequests"
            | "CreateFleet"
            | "DescribeFleets"
            | "DescribeFleetInstances"
            | "DeleteFleets" => {
                common::dry_run(input)?;
                self.spot(ctx, op, input)?
            }
            "CreateVpcEndpointServiceConfiguration"
            | "DescribeVpcEndpointServiceConfigurations"
            | "ModifyVpcEndpointServiceConfiguration"
            | "DeleteVpcEndpointServiceConfigurations"
            | "DescribeVpcEndpointServicePermissions"
            | "ModifyVpcEndpointServicePermissions"
            | "DescribeVpcEndpointServices" => {
                common::dry_run(input)?;
                self.endpoint_service(ctx, op, input)?
            }
            "GetEbsEncryptionByDefault"
            | "EnableEbsEncryptionByDefault"
            | "DisableEbsEncryptionByDefault"
            | "ModifyEbsDefaultKmsKeyId"
            | "DescribeSnapshotAttribute"
            | "ModifySnapshotAttribute"
            | "ResetSnapshotAttribute"
            | "CopySnapshot"
            | "CreateSnapshots"
            | "AssociateIamInstanceProfile"
            | "DisassociateIamInstanceProfile"
            | "ReplaceIamInstanceProfileAssociation"
            | "DescribeIamInstanceProfileAssociations"
            | "AllocateHosts"
            | "DescribeHosts"
            | "ModifyHosts"
            | "ReleaseHosts"
            | "CreateCarrierGateway"
            | "DeleteCarrierGateway"
            | "DescribeCarrierGateways"
            | "DescribeReservedInstances"
            | "DescribeReservedInstancesOfferings"
            | "PurchaseReservedInstancesOffering"
            | "GetConsoleOutput"
            | "GetPasswordData"
            | "GetInstanceUefiData"
            | "GetLaunchTemplateData"
            | "ModifyInstanceMetadataOptions"
            | "MonitorInstances"
            | "UnmonitorInstances"
            | "ModifySecurityGroupRules"
            | "UpdateSecurityGroupRuleDescriptionsIngress"
            | "UpdateSecurityGroupRuleDescriptionsEgress"
            | "ReplaceRouteTableAssociation"
            | "ModifyVolumeAttribute"
            | "EnableVolumeIO"
            | "ResetImageAttribute"
            | "ResetNetworkInterfaceAttribute"
            | "GetSecurityGroupsForVpc"
            | "GetManagedResourceVisibility"
            | "DescribeVpcClassicLink"
            | "DescribeVpcClassicLinkDnsSupport"
            | "EnableVpcClassicLink"
            | "DisableVpcClassicLink"
            | "EnableVpcClassicLinkDnsSupport"
            | "DisableVpcClassicLinkDnsSupport" => {
                common::dry_run(input)?;
                self.misc(ctx, op, input)?
            }
            _ => return Ok(None),
        };
        Ok(Some(out))
    }

    fn custom(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(out) = self.extended(ctx, op, input)? {
            return Ok(out);
        }
        if op.contains("LaunchTemplate") {
            return self.launch_template(ctx, op, input);
        }
        if matches!(
            op,
            "StartInstances"
                | "StopInstances"
                | "RebootInstances"
                | "DescribeInstanceStatus"
                | "ModifyInstanceAttribute"
                | "DescribeInstanceTypeOfferings"
        ) {
            return self.instance(ctx, op, input);
        }
        if matches!(
            op,
            "CreateNetworkAclEntry"
                | "ReplaceNetworkAclEntry"
                | "DeleteNetworkAclEntry"
                | "ReplaceNetworkAclAssociation"
                | "CreateDhcpOptions"
                | "DeleteDhcpOptions"
                | "AssociateDhcpOptions"
                | "CreateVpcPeeringConnection"
                | "AcceptVpcPeeringConnection"
                | "RejectVpcPeeringConnection"
                | "DeleteVpcPeeringConnection"
                | "ModifyVpcPeeringConnectionOptions"
                | "CreateFlowLogs"
                | "DeleteFlowLogs"
                | "CreateEgressOnlyInternetGateway"
                | "DeleteEgressOnlyInternetGateway"
                | "DescribeRegions"
                | "DescribeAccountAttributes"
        ) {
            return self.network(ctx, op, input);
        }
        if matches!(
            op,
            "CreateNetworkInterface"
                | "DeleteNetworkInterface"
                | "AttachNetworkInterface"
                | "DetachNetworkInterface"
                | "ModifyNetworkInterfaceAttribute"
                | "DescribeNetworkInterfaceAttribute"
                | "DescribeManagedPrefixLists"
                | "GetManagedPrefixListEntries"
                | "CreateManagedPrefixList"
                | "ModifyManagedPrefixList"
                | "DeleteManagedPrefixList"
        ) {
            return self.interfaces(ctx, op, input);
        }
        if op.contains("Image") {
            return self.image(ctx, op, input);
        }
        if op.contains("Snapshot") {
            return self.snapshot(ctx, op, input);
        }
        if op.contains("Volume") {
            return self.volume(ctx, op, input);
        }
        if op.contains("KeyPair") {
            return self.key_pair(ctx, op, input);
        }
        if op.contains("TransitGateway") {
            return self.transit_gateway(ctx, op, input);
        }
        if matches!(
            op,
            "CreateVpcEndpoint"
                | "ModifyVpcEndpoint"
                | "DeleteVpcEndpoints"
                | "DescribePrefixLists"
        ) {
            return self.vpc_endpoint(ctx, op, input);
        }
        let b = &input.body;
        let s = |k: &str| b[k].as_str().unwrap_or_default().to_string();
        let ok = json!({"Return": true});
        Ok(match op {
            "AuthorizeSecurityGroupIngress"
            | "AuthorizeSecurityGroupEgress"
            | "RevokeSecurityGroupIngress"
            | "RevokeSecurityGroupEgress" => {
                return self.sg_change(ctx, op, input);
            }
            "ModifySubnetAttribute" => {
                let rec = self.need(ctx, "subnet", &s("SubnetId"))?;
                let mut body = rec.body.clone();
                let on = |v: &Value| {
                    v["Value"]
                        .as_str()
                        .map(|x| x == "true")
                        .or(v["Value"].as_bool())
                        .unwrap_or(false)
                };
                for k in [
                    "MapPublicIpOnLaunch",
                    "AssignIpv6AddressOnCreation",
                    "EnableDns64",
                    "MapCustomerOwnedIpOnLaunch",
                ] {
                    if let Some(v) = b.get(k) {
                        body[k] = json!(on(v));
                    }
                }
                for (k, f) in [
                    (
                        "EnableResourceNameDnsARecordOnLaunch",
                        "EnableResourceNameDnsARecord",
                    ),
                    (
                        "EnableResourceNameDnsAAAARecordOnLaunch",
                        "EnableResourceNameDnsAAAARecord",
                    ),
                ] {
                    if let Some(v) = b.get(k) {
                        body["PrivateDnsNameOptionsOnLaunch"][f] = json!(on(v));
                    }
                }
                if let Some(v) = b
                    .get("PrivateDnsHostnameTypeOnLaunch")
                    .and_then(Value::as_str)
                {
                    body["PrivateDnsNameOptionsOnLaunch"]["HostnameType"] = json!(v);
                }
                self.save(ctx, rec, body)?;
                self.render(ctx, "subnet", &json!({}))
            }
            "AttachInternetGateway" | "DetachInternetGateway" => {
                let rec = self.need(ctx, "internet_gateway", &s("InternetGatewayId"))?;
                self.need(ctx, "vpc", &s("VpcId"))?;
                let mut body = rec.body.clone();
                if op.starts_with("Attach") {
                    if body["Attachments"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty())
                    {
                        return Err(invalid(
                            "Resource.AlreadyAssociated",
                            "resource is already attached",
                        ));
                    }
                    body["Attachments"] = json!([{"VpcId": s("VpcId"), "State": "available"}]);
                } else {
                    body["Attachments"] = json!([]);
                }
                self.save(ctx, rec, body)?;
                self.render(ctx, "internet_gateway", &json!({}))
            }
            "RunInstances" => {
                let (reservation, instances) = self.launch(ctx, input)?;
                self.render(ctx, "instance", &json!({"ReservationId": reservation, "OwnerId": Self::parent(ctx).0, "Groups": [], "Instances": instances}))
            }
            "DescribeInstances" => {
                let (account, parent) = Self::parent(ctx);
                let ids = strings(b.get("InstanceId"));
                let mut recs = self
                    .generic
                    .engine()
                    .list(&ctx.sandbox, "instance", &parent);
                if let Some(missing) = ids.iter().find(|i| !recs.iter().any(|r| r.name == **i)) {
                    return Err(CloudError::not_found(format!(
                        "The instance ID '{missing}' does not exist"
                    ))
                    .with_code("InvalidInstanceID.NotFound"));
                }
                if !ids.is_empty() {
                    recs.retain(|r| ids.contains(&r.name));
                }
                let mut f = filters(input);
                for (name, _) in &mut f {
                    if name == "instance-state-name" {
                        *name = "state.name".into();
                    }
                }
                recs.retain(|r| matches(&r.body, &f));
                let reservations: Vec<Value> = recs.iter().map(|r| {
                    let mut inst = r.body.clone();
                    if let Some(o) = inst.as_object_mut() {
                        o.retain(|k, _| !k.starts_with('_'));
                    }
                    json!({"ReservationId": r.body["_reservation"], "OwnerId": account, "Groups": [], "Instances": [inst]})
                }).collect();
                self.render(ctx, "instance", &json!({ "Reservations": reservations }))
            }
            "TerminateInstances" => {
                let out = self.terminate_instances(ctx, input)?;
                self.render(ctx, "instance", &json!({ "TerminatingInstances": out }))
            }
            "DescribeInstanceAttribute" => {
                let id = s("InstanceId");
                let rec = self.need(ctx, "instance", &id)?;
                let attr = b["Attribute"].as_str().unwrap_or_default();
                let key = format!(
                    "{}{}",
                    attr[..1.min(attr.len())].to_ascii_uppercase(),
                    attr.get(1..).unwrap_or_default()
                );
                let value = match attr {
                    "disableApiTermination" | "disableApiStop" => {
                        json!({"Value": rec.body[format!("_{attr}")] == true})
                    }
                    "instanceInitiatedShutdownBehavior" => {
                        json!({"Value": rec.body["_instanceInitiatedShutdownBehavior"].as_str().unwrap_or("stop")})
                    }
                    "ebsOptimized" => json!({"Value": rec.body["EbsOptimized"]}),
                    "sourceDestCheck" => json!({"Value": rec.body["SourceDestCheck"]}),
                    "instanceType" => json!({"Value": rec.body["InstanceType"]}),
                    "userData" => match rec.body["_userData"].as_str() {
                        Some(data) => json!({ "Value": data }),
                        None => json!({}),
                    },
                    "groupSet" => {
                        return Ok(self.render(
                            ctx,
                            "instance",
                            &json!({"InstanceId": id, "Groups": rec.body["SecurityGroups"]}),
                        ))
                    }
                    _ => json!({}),
                };
                self.render(ctx, "instance", &json!({ "InstanceId": id, key: value }))
            }
            "DescribeInstanceCreditSpecifications" => {
                let items: Vec<Value> = strings(b.get("InstanceId"))
                    .into_iter()
                    .map(|i| json!({"InstanceId": i, "CpuCredits": "unlimited"}))
                    .collect();
                self.render(
                    ctx,
                    "instance",
                    &json!({ "InstanceCreditSpecifications": items }),
                )
            }
            "DescribeAvailabilityZones" => {
                let region = match &ctx.scope {
                    Scope::Aws { region, .. } => region.clone(),
                    _ => "us-east-1".into(),
                };
                let short: String = region
                    .split('-')
                    .map(|p| p.chars().next().unwrap_or_default())
                    .collect();
                let names = strings(b.get("ZoneName"));
                let ids = strings(b.get("ZoneId"));
                let f = filters(input);
                let zones: Vec<Value> = ["a", "b", "c", "d", "e", "f"]
                    .iter()
                    .enumerate()
                    .map(|(i, l)| json!({
                        "ZoneName": format!("{region}{l}"), "ZoneId": format!("{short}{}-az{}", region.rsplit('-').next().unwrap_or("1"), i + 1),
                        "State": "available", "OptInStatus": "opt-in-not-required", "Messages": [], "RegionName": region,
                        "GroupName": region, "NetworkBorderGroup": region, "ZoneType": "availability-zone", "GroupLongName": region,
                    }))
                    .filter(|z| names.is_empty() || names.iter().any(|n| z["ZoneName"] == n.as_str()))
                    .filter(|z| ids.is_empty() || ids.iter().any(|n| z["ZoneId"] == n.as_str()))
                    .filter(|z| matches(z, &f))
                    .map(|mut z| {
                        if let Some(state) = z.as_object_mut().and_then(|o| o.remove("State")) {
                            z["zoneState"] = state;
                        }
                        z
                    })
                    .collect();
                self.render(ctx, "instance", &json!({ "AvailabilityZones": zones }))
            }
            "DescribeInstanceTypes" => {
                let items: Vec<Value> = strings(b.get("InstanceType")).into_iter().map(|t| json!({
                    "InstanceType": t, "CurrentGeneration": true, "BurstablePerformanceSupported": t.starts_with('t'),
                    "ProcessorInfo": {"SupportedArchitectures": ["x86_64"]}, "VCpuInfo": {"DefaultVCpus": 2, "DefaultCores": 1, "DefaultThreadsPerCore": 2},
                    "MemoryInfo": {"SizeInMiB": 1024}, "SupportedRootDeviceTypes": ["ebs"], "SupportedVirtualizationTypes": ["hvm"],
                    "NetworkInfo": {"EnaSupport": "required", "MaximumNetworkInterfaces": 2}, "Hypervisor": "nitro",
                })).collect();
                self.render(ctx, "instance", &json!({ "InstanceTypes": items }))
            }
            "DescribeAddressesAttribute" => {
                let ids = strings(b.get("AllocationId"));
                let parent = Self::parent(ctx).1;
                let items: Vec<Value> = self
                    .generic
                    .engine()
                    .list(&ctx.sandbox, "address", &parent)
                    .into_iter()
                    .filter(|a| ids.is_empty() || ids.contains(&a.name))
                    .map(|a| json!({"AllocationId": a.name, "PublicIp": a.body["PublicIp"]}))
                    .collect();
                self.render(ctx, "address", &json!({ "Addresses": items }))
            }
            "AllocateAddress" => {
                let id = self.id("eipalloc");
                let d = self.host.ids.pick_alphabet(6, b"0123456789");
                let ip = format!("54.{}.{}.{}", &d[..2], &d[2..4], &d[4..]);
                let region = Self::parent(ctx)
                    .1
                    .rsplit('/')
                    .next()
                    .unwrap_or("us-east-1")
                    .to_string();
                let body = json!({"AllocationId": id, "PublicIp": ip, "Domain": "vpc", "PublicIpv4Pool": "amazon", "NetworkBorderGroup": region, "Tags": Self::tags_of(input)});
                self.create(ctx, "address", &id, body.clone())?;
                self.render(ctx, "address", &json!({"PublicIp": ip, "AllocationId": id, "Domain": "vpc", "PublicIpv4Pool": "amazon", "NetworkBorderGroup": body["NetworkBorderGroup"]}))
            }
            "AssociateAddress" | "DisassociateAddress" => {
                let parent = Self::parent(ctx).1;
                let rec = if op == "AssociateAddress" {
                    self.need(ctx, "address", &s("AllocationId"))?
                } else {
                    self.generic
                        .engine()
                        .list(&ctx.sandbox, "address", &parent)
                        .into_iter()
                        .find(|a| a.body["AssociationId"] == s("AssociationId").as_str())
                        .ok_or_else(|| {
                            invalid(
                                "InvalidAssociationID.NotFound",
                                "The association ID does not exist",
                            )
                        })?
                };
                let mut body = rec.body.clone();
                let assoc = self.id("eipassoc");
                if op == "AssociateAddress" {
                    body["AssociationId"] = json!(assoc);
                    for k in ["InstanceId", "NetworkInterfaceId", "PrivateIpAddress"] {
                        if let Some(v) = b.get(k) {
                            body[k] = v.clone();
                        }
                    }
                } else if let Some(o) = body.as_object_mut() {
                    for k in [
                        "AssociationId",
                        "InstanceId",
                        "NetworkInterfaceId",
                        "PrivateIpAddress",
                    ] {
                        o.remove(k);
                    }
                }
                self.save(ctx, rec, body)?;
                self.render(
                    ctx,
                    "address",
                    &if op == "AssociateAddress" {
                        json!({"AssociationId": assoc})
                    } else {
                        json!({})
                    },
                )
            }
            "CreateNatGateway" => {
                let subnet = self.need(ctx, "subnet", &s("SubnetId"))?;
                let id = self.id("nat");
                let mut addresses = Vec::new();
                if let Some(alloc) = b.get("AllocationId").and_then(Value::as_str) {
                    let a = self.need(ctx, "address", alloc)?;
                    addresses.push(json!({"AllocationId": alloc, "PublicIp": a.body["PublicIp"], "PrivateIp": "10.0.0.10", "NetworkInterfaceId": self.id("eni"), "IsPrimary": true, "Status": "succeeded"}));
                }
                let body = json!({
                    "NatGatewayId": id, "SubnetId": s("SubnetId"), "VpcId": subnet.body["VpcId"], "State": "available",
                    "ConnectivityType": b.get("ConnectivityType").cloned().unwrap_or(json!("public")),
                    "NatGatewayAddresses": addresses, "Tags": Self::tags_of(input),
                    "CreateTime": self.host.clock.now().format(&time::format_description::well_known::Rfc3339).unwrap_or_default(),
                });
                self.create(ctx, "nat_gateway", &id, body.clone())?;
                self.render(ctx, "nat_gateway", &json!({ "NatGateway": body }))
            }
            "DeleteNatGateway" => {
                let id = s("NatGatewayId");
                let rec = self.need(ctx, "nat_gateway", &id)?;
                let mut body = rec.body.clone();
                body["State"] = json!("deleted");
                self.save(ctx, rec, body)?;
                self.render(ctx, "nat_gateway", &json!({ "NatGatewayId": id }))
            }
            "CreateRoute" | "ReplaceRoute" | "DeleteRoute" => {
                let rec = self.need(ctx, "route_table", &s("RouteTableId"))?;
                let dest_key = [
                    "DestinationCidrBlock",
                    "DestinationIpv6CidrBlock",
                    "DestinationPrefixListId",
                ]
                .into_iter()
                .find(|k| b.get(*k).is_some())
                .unwrap_or("DestinationCidrBlock");
                let dest = b[dest_key].clone();
                let mut body = rec.body.clone();
                let mut routes: Vec<Value> = body["Routes"].as_array().cloned().unwrap_or_default();
                let pos = routes.iter().position(|r| r[dest_key] == dest);
                let mut route =
                    json!({ dest_key: dest, "State": "active", "Origin": "CreateRoute" });
                for k in [
                    "GatewayId",
                    "NatGatewayId",
                    "InstanceId",
                    "NetworkInterfaceId",
                    "VpcPeeringConnectionId",
                    "TransitGatewayId",
                    "EgressOnlyInternetGatewayId",
                    "LocalGatewayId",
                    "CarrierGatewayId",
                    "VpcEndpointId",
                    "CoreNetworkArn",
                ] {
                    if let Some(v) = b.get(k) {
                        route[k] = v.clone();
                    }
                }
                match (op, pos) {
                    ("CreateRoute", Some(_)) => {
                        return Err(invalid(
                            "RouteAlreadyExists",
                            "The route identified by the destination already exists.",
                        ))
                    }
                    ("CreateRoute", None) => routes.push(route),
                    ("ReplaceRoute", Some(i)) => routes[i] = route,
                    ("DeleteRoute", Some(i)) => {
                        routes.remove(i);
                    }
                    _ => {
                        return Err(invalid(
                            "InvalidRoute.NotFound",
                            "no route with the destination was found",
                        ))
                    }
                }
                body["Routes"] = json!(routes);
                self.save(ctx, rec, body)?;
                self.render(ctx, "route_table", &ok)
            }
            "AssociateRouteTable" => {
                let rec = self.need(ctx, "route_table", &s("RouteTableId"))?;
                let assoc = self.id("rtbassoc");
                let mut a = json!({"RouteTableAssociationId": assoc, "RouteTableId": rec.name, "Main": false, "AssociationState": {"State": "associated"}});
                for k in ["SubnetId", "GatewayId"] {
                    if let Some(v) = b.get(k) {
                        a[k] = v.clone();
                    }
                }
                let mut body = rec.body.clone();
                let mut list: Vec<Value> =
                    body["Associations"].as_array().cloned().unwrap_or_default();
                list.push(a);
                body["Associations"] = json!(list);
                self.save(ctx, rec, body)?;
                self.render(
                    ctx,
                    "route_table",
                    &json!({"AssociationId": assoc, "AssociationState": {"State": "associated"}}),
                )
            }
            "DisassociateRouteTable" => {
                let id = s("AssociationId");
                let parent = Self::parent(ctx).1;
                let rec = self
                    .generic
                    .engine()
                    .list(&ctx.sandbox, "route_table", &parent)
                    .into_iter()
                    .find(|r| {
                        r.body["Associations"].as_array().is_some_and(|a| {
                            a.iter()
                                .any(|x| x["RouteTableAssociationId"] == id.as_str())
                        })
                    })
                    .ok_or_else(|| {
                        invalid(
                            "InvalidAssociationID.NotFound",
                            &format!("The association ID '{id}' does not exist"),
                        )
                    })?;
                let mut body = rec.body.clone();
                if let Some(a) = body["Associations"].as_array_mut() {
                    a.retain(|x| x["RouteTableAssociationId"] != id.as_str());
                }
                self.save(ctx, rec, body)?;
                self.render(ctx, "route_table", &json!({}))
            }
            "CreateTags" | "DeleteTags" => {
                let tags: Vec<Value> = match b.get("Tag") {
                    Some(Value::Array(a)) => a.clone(),
                    Some(o @ Value::Object(_)) => vec![o.clone()],
                    _ => vec![],
                };
                for id in strings(b.get("ResourceId")) {
                    let rec = self.find_any(ctx, &id);
                    let image = match rec {
                        Some(_) => None,
                        None => self.registered_image(ctx, &id),
                    };
                    let mut body =
                        rec.as_ref()
                            .map(|r| r.body.clone())
                            .or(image)
                            .ok_or_else(|| {
                                invalid("InvalidID", &format!("The ID '{id}' is not valid"))
                            })?;
                    let mut current: Vec<Value> =
                        body["Tags"].as_array().cloned().unwrap_or_default();
                    for t in &tags {
                        current.retain(|c| {
                            c["Key"] != t["Key"]
                                || (op == "DeleteTags"
                                    && t.get("Value").is_some_and(|v| *v != c["Value"]))
                        });
                        if op == "CreateTags" {
                            current.push(json!({"Key": t["Key"], "Value": t.get("Value").cloned().unwrap_or(json!(""))}));
                        }
                    }
                    body["Tags"] = json!(current);
                    match rec {
                        Some(rec) => {
                            self.save(ctx, rec, body)?;
                        }
                        None => self.put_image(ctx, &body)?,
                    }
                }
                self.render(ctx, "vpc", &json!({"Return": true}))
            }
            "DescribeTags" => {
                let parent = Self::parent(ctx).1;
                let f = filters(input);
                let mut out = Vec::new();
                for r in gen::CRUD_RESOURCES {
                    for rec in self
                        .generic
                        .engine()
                        .list(&ctx.sandbox, r.type_name, &parent)
                    {
                        for t in rec.body["Tags"].as_array().into_iter().flatten() {
                            let item = json!({"ResourceId": rec.name, "ResourceType": r.type_name.replace('_', "-"), "Key": t["Key"], "Value": t["Value"]});
                            if matches(&item, &f) {
                                out.push(item);
                            }
                        }
                    }
                }
                for image in self.own_images(ctx) {
                    for t in image["Tags"].as_array().into_iter().flatten() {
                        let item = json!({"ResourceId": image["ImageId"], "ResourceType": "image", "Key": t["Key"], "Value": t["Value"]});
                        if matches(&item, &f) {
                            out.push(item);
                        }
                    }
                }
                self.render(ctx, "vpc", &json!({ "Tags": out }))
            }
            "ModifyVpcAttribute" | "DescribeVpcAttribute" => {
                let id = b["VpcId"].as_str().unwrap_or_default().to_string();
                let rec = self.get(ctx, "vpc", &id).ok_or_else(|| {
                    CloudError::not_found(format!("The vpc ID '{id}' does not exist"))
                        .with_code("InvalidVpcID.NotFound")
                })?;
                if op == "ModifyVpcAttribute" {
                    let mut body = rec.body.clone();
                    for k in [
                        "EnableDnsSupport",
                        "EnableDnsHostnames",
                        "EnableNetworkAddressUsageMetrics",
                    ] {
                        if let Some(v) = b.get(k) {
                            let on = v["Value"]
                                .as_str()
                                .map(|s| s == "true")
                                .or(v["Value"].as_bool())
                                .unwrap_or(false);
                            body[k] = json!({ "Value": on });
                        }
                    }
                    self.save(ctx, rec, body)?;
                    self.render(ctx, "vpc", &json!({"Return": true}))
                } else {
                    let attr = pascal(b["Attribute"].as_str().unwrap_or_default());
                    let attr = format!("{}{}", attr[..1].to_ascii_uppercase(), &attr[1..]);
                    self.render(ctx, "vpc", &json!({ "VpcId": id, attr.clone(): rec.body.get(&attr).cloned().unwrap_or(json!({"Value": false})) }))
                }
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}

impl Ec2 {
    /// `RunInstances`: the reservation id and the instances it created.
    fn launch(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(String, Vec<Value>), CloudError> {
        let b = &input.body;
        let (account, parent) = Self::parent(ctx);
        let region = parent.rsplit('/').next().unwrap_or("us-east-1").to_string();
        let count = b
            .get("MinCount")
            .and_then(scalar)
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(1)
            .max(1);
        if count > 1000 {
            return Err(invalid(
                "InstanceLimitExceeded",
                "You have requested more instances than your current instance limit allows.",
            ));
        }
        if let Some(name) = b.get("KeyName").and_then(Value::as_str) {
            let known = self
                .generic
                .engine()
                .list(&ctx.sandbox, "key_pair", &parent)
                .into_iter()
                .any(|k| k.body["KeyName"] == name);
            if !known {
                return Err(invalid(
                    "InvalidKeyPair.NotFound",
                    &format!("The key pair '{name}' does not exist"),
                ));
            }
        }
        let image = self.image_of(ctx, b["ImageId"].as_str().unwrap_or_default());
        let of_image = |k: &str, other: &str| {
            image
                .as_ref()
                .and_then(|i| i[k].as_str())
                .unwrap_or(other)
                .to_string()
        };
        let root_device = of_image("RootDeviceName", "/dev/xvda");
        let devices = self.block_devices(ctx, b, image.as_ref())?;
        let subnet = match b.get("SubnetId").and_then(Value::as_str) {
            Some(id) => Some(self.need(ctx, "subnet", id)?),
            None => None,
        };
        let vpc_id = subnet
            .as_ref()
            .map(|s| s.body["VpcId"].clone())
            .unwrap_or(Value::Null);
        let placement = &b["Placement"];
        let mut az = subnet
            .as_ref()
            .map(|s| s.body["AvailabilityZone"].clone())
            .or_else(|| placement["AvailabilityZone"].as_str().map(|z| json!(z)))
            .unwrap_or(json!(format!("{region}a")));
        let host = match placement["HostId"].as_str() {
            Some(id) => {
                let host = self.current(ctx, "dedicated_host", id)?.body;
                if host["State"] != "available"
                    || subnet.is_some() && host["AvailabilityZone"] != az
                {
                    return Err(invalid(
                        "InvalidHostState",
                        &format!("The host {id} cannot take the instance"),
                    ));
                }
                az = host["AvailabilityZone"].clone();
                Some(id)
            }
            None => None,
        };
        let tenancy = placement["Tenancy"].as_str().unwrap_or(if host.is_some() {
            "host"
        } else {
            "default"
        });
        if tenancy == "host" && host.is_none() {
            return Err(common::unsupported(
                "MCLE places an instance on a dedicated host only when HostId names it",
            ));
        }
        let profile = match &b["IamInstanceProfile"] {
            Value::Null => Value::Null,
            given => self.profile(ctx, given)?,
        };
        let mut group_ids = strings(b.get("SecurityGroupId"));
        if group_ids.is_empty() {
            if let Some(sg) = self
                .generic
                .engine()
                .list(&ctx.sandbox, "security_group", &parent)
                .into_iter()
                .find(|g| g.body["VpcId"] == vpc_id && g.body["GroupName"] == "default")
            {
                group_ids.push(sg.name);
            }
        }
        let groups: Vec<Value> = group_ids
            .iter()
            .map(|g| {
                let name = self
                    .get(ctx, "security_group", g)
                    .map(|r| r.body["GroupName"].clone())
                    .unwrap_or(json!("default"));
                json!({"GroupId": g, "GroupName": name})
            })
            .collect();
        let reservation = format!("r-{}", self.host.ids.alnum(17).to_ascii_lowercase());
        let now = self
            .host
            .clock
            .now()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default();
        let tags = Self::tags_of(input);
        let mut instances = Vec::new();
        for n in 0..count {
            let (id, eni) = (self.id("i"), self.id("eni"));
            let volumes: Vec<(String, &volumes::Device)> =
                devices.iter().map(|d| (self.id("vol"), d)).collect();
            let mapped: Vec<Value> = volumes
                .iter()
                .map(|(vol, d)| {
                    json!({"DeviceName": d.name, "Ebs": {"VolumeId": vol, "Status": "attached",
                                "DeleteOnTermination": d.delete_on_termination, "AttachTime": now}})
                })
                .collect();
            let attach_id = self.id("eni-attach");
            let d = self.host.ids.pick_alphabet(2, b"0123456789");
            let ip = match &subnet {
                Some(s) => self.free_addresses(ctx, s, false, 1)?.remove(0),
                None => format!("10.0.{}.{}", n, 10 + d.parse::<u32>().unwrap_or(0)),
            };
            let dns = addressing::private_dns(&ip);
            let inst = json!({
                "InstanceId": id, "ImageId": b["ImageId"], "InstanceType": b.get("InstanceType").cloned().unwrap_or(json!("m1.small")),
                "State": {"Code": 16, "Name": "running"}, "SubnetId": b.get("SubnetId").cloned().unwrap_or(Value::Null), "VpcId": vpc_id,
                "PrivateIpAddress": ip, "PrivateDnsName": dns, "PublicDnsName": "", "AmiLaunchIndex": n, "LaunchTime": now,
                "Placement": {"AvailabilityZone": az, "Tenancy": tenancy, "GroupName": "", "HostId": host}, "Monitoring": {"State": "disabled"},
                "Architecture": of_image("Architecture", "x86_64"), "RootDeviceType": "ebs", "RootDeviceName": root_device, "VirtualizationType": "hvm",
                "Hypervisor": "xen", "EbsOptimized": false, "EnaSupport": true, "SourceDestCheck": true, "KeyName": b.get("KeyName").cloned().unwrap_or(Value::Null),
                "IamInstanceProfile": profile,
                "BlockDeviceMappings": mapped,
                "SecurityGroups": groups,
                "NetworkInterfaces": [{"NetworkInterfaceId": eni, "SubnetId": b.get("SubnetId").cloned().unwrap_or(Value::Null), "VpcId": vpc_id, "PrivateIpAddress": ip, "PrivateDnsName": dns, "Status": "in-use", "SourceDestCheck": true, "InterfaceType": "interface", "OwnerId": account,
                    "Attachment": {"AttachmentId": attach_id, "DeviceIndex": 0, "Status": "attached", "DeleteOnTermination": true, "AttachTime": now, "NetworkCardIndex": 0},
                    "Groups": groups, "PrivateIpAddresses": [{"PrivateIpAddress": ip, "PrivateDnsName": dns, "Primary": true}]}],
                "MetadataOptions": {"State": "applied", "HttpTokens": "required", "HttpPutResponseHopLimit": 2, "HttpEndpoint": "enabled", "HttpProtocolIpv6": "disabled", "InstanceMetadataTags": "disabled"},
                "CpuOptions": {"CoreCount": 1, "ThreadsPerCore": 2}, "CapacityReservationSpecification": {"CapacityReservationPreference": "open"},
                "HibernationOptions": {"Configured": false}, "EnclaveOptions": {"Enabled": false}, "MaintenanceOptions": {"AutoRecovery": "default"},
                "PrivateDnsNameOptions": {"HostnameType": "ip-name", "EnableResourceNameDnsARecord": false, "EnableResourceNameDnsAAAARecord": false},
                "BootMode": "uefi-preferred", "CurrentInstanceBootMode": "legacy-bios", "PlatformDetails": of_image("PlatformDetails", "Linux/UNIX"), "UsageOperation": of_image("UsageOperation", "RunInstances"),
                "Tags": tags, "_reservation": reservation,
                "_userData": b.get("UserData").cloned().unwrap_or(Value::Null),
                "_disableApiTermination": b["DisableApiTermination"] == true || b["DisableApiTermination"] == "true",
                "_disableApiStop": b["DisableApiStop"] == true || b["DisableApiStop"] == "true",
                "_instanceInitiatedShutdownBehavior": b.get("InstanceInitiatedShutdownBehavior").cloned().unwrap_or(json!("stop")),
            });
            self.create(ctx, "instance", &id, inst.clone())?;
            for (vol, d) in &volumes {
                let mut v = d.volume.clone();
                v["VolumeId"] = json!(vol);
                v["State"] = json!("in-use");
                v["AvailabilityZone"] = az.clone();
                v["CreateTime"] = json!(now);
                v["Attachments"] = json!([{"InstanceId": id, "Device": d.name, "State": "attached",
                            "DeleteOnTermination": d.delete_on_termination, "VolumeId": vol, "AttachTime": now}]);
                self.create(ctx, "volume", vol, v)?;
            }
            self.create(ctx, "network_interface", &eni, json!({
                        "NetworkInterfaceId": eni, "SubnetId": b.get("SubnetId").cloned().unwrap_or(Value::Null), "VpcId": vpc_id,
                        "AvailabilityZone": az, "PrivateIpAddress": ip, "PrivateDnsName": dns,
                        "PrivateIpAddresses": [{"PrivateIpAddress": ip, "PrivateDnsName": dns, "Primary": true}],
                        "Description": "", "InterfaceType": "interface", "RequesterManaged": false, "Status": "in-use",
                        "OwnerId": account, "Groups": groups, "SourceDestCheck": true, "Ipv6Addresses": [], "Tags": [],
                        "Attachment": {"AttachmentId": attach_id, "InstanceId": id, "DeviceIndex": 0, "Status": "attached", "DeleteOnTermination": true, "AttachTime": now},
                    }))?;
            instances.push(inst);
        }
        Ok((reservation, instances))
    }

    fn terminate_instances(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Vec<Value>, CloudError> {
        let b = &input.body;
        let mut out = Vec::new();
        for id in strings(b.get("InstanceId")) {
            let rec = self.need(ctx, "instance", &id)?;
            instances::protected(&rec.body, "disableApiTermination", &id)?;
            let previous = rec.body["State"].clone();
            let mut body = rec.body.clone();
            body["State"] = json!({"Code": 48, "Name": "terminated"});
            for m in body["BlockDeviceMappings"]
                .as_array()
                .cloned()
                .unwrap_or_default()
            {
                if let Some(v) = m.pointer("/Ebs/VolumeId").and_then(Value::as_str) {
                    let Some(vol) = self.get(ctx, "volume", v) else {
                        continue;
                    };
                    if m["Ebs"]["DeleteOnTermination"] == false {
                        let mut kept = vol.body.clone();
                        kept["State"] = json!("available");
                        kept["Attachments"] = json!([]);
                        self.save(ctx, vol, kept)?;
                    } else {
                        self.generic
                            .engine()
                            .delete(&ctx.sandbox, "volume", &vol.id);
                    }
                }
            }
            for n in body["NetworkInterfaces"]
                .as_array()
                .cloned()
                .unwrap_or_default()
            {
                if let Some(e) = n["NetworkInterfaceId"]
                    .as_str()
                    .and_then(|e| self.get(ctx, "network_interface", e))
                {
                    if e.body["Attachment"]["DeleteOnTermination"] == false {
                        let mut kept = e.body.clone();
                        kept["Status"] = json!("available");
                        if let Some(o) = kept.as_object_mut() {
                            o.remove("Attachment");
                        }
                        self.save(ctx, e, kept)?;
                    } else {
                        self.generic
                            .engine()
                            .delete(&ctx.sandbox, "network_interface", &e.id);
                    }
                }
            }
            body["BlockDeviceMappings"] = json!([]);
            self.save(ctx, rec, body)?;
            out.push(json!({"InstanceId": id, "CurrentState": {"Code": 48, "Name": "terminated"}, "PreviousState": previous}));
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Ec2 {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let _turn = self.turn.lock().await;
        let Some(binding) = meta.crud else {
            return self.custom(ctx, meta.name, &input);
        };
        if binding.resource == "network_acl" {
            self.sync_acl_associations(ctx)?;
            if meta.name == "DeleteNetworkAcl" {
                let id = input.body["NetworkAclId"].as_str().unwrap_or_default();
                if let Some(acl) = self.get(ctx, "network_acl", id) {
                    let used = acl.body["Associations"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty());
                    if used || acl.body["IsDefault"] == true {
                        return Err(invalid(
                            "DependencyViolation",
                            &format!(
                                "The network ACL '{id}' has dependencies and cannot be deleted."
                            ),
                        ));
                    }
                }
            }
        }
        match binding.verb {
            CrudVerb::List => return self.list(ctx, meta, binding.resource, &input),
            CrudVerb::Delete if binding.resource == "vpc" => {
                self.delete_vpc_dependents(ctx, input.body["VpcId"].as_str().unwrap_or_default())?;
            }
            _ => {}
        }
        if meta.name == "DeleteSecurityGroup" {
            let gid = input.body["GroupId"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let parent = Self::parent(ctx).1;
            for r in self
                .generic
                .engine()
                .list(&ctx.sandbox, "security_group_rule", &parent)
            {
                if r.body["GroupId"] == gid.as_str() {
                    self.generic
                        .engine()
                        .delete(&ctx.sandbox, "security_group_rule", &r.id);
                }
            }
        }
        if meta.name == "CreateSecurityGroup" {
            let (vpc, name) = (&input.body["VpcId"], &input.body["GroupName"]);
            let parent = Self::parent(ctx).1;
            let taken = self
                .generic
                .engine()
                .list(&ctx.sandbox, "security_group", &parent)
                .iter()
                .any(|g| g.body["VpcId"] == *vpc && g.body["GroupName"] == *name);
            if taken {
                return Err(CloudError::new(
                    ErrorKind::Conflict,
                    format!(
                        "The security group '{}' already exists for VPC '{}'",
                        name.as_str().unwrap_or_default(),
                        vpc.as_str().unwrap_or_default()
                    ),
                )
                .with_code("InvalidGroup.Duplicate"));
            }
        }
        if meta.name == "CreateRouteTable" {
            let cidr = self
                .get(ctx, "vpc", input.body["VpcId"].as_str().unwrap_or_default())
                .map(|v| v.body["CidrBlock"].clone());
            if let (Some(cidr), Some(o)) = (cidr, input.body.as_object_mut()) {
                o.insert("Routes".into(), json!([{"DestinationCidrBlock": cidr, "GatewayId": "local", "State": "active", "Origin": "CreateRouteTable"}]));
            }
        }
        if meta.name == "CreateVpc" {
            let ipv6 = self.new_vpc_ipv6(ctx, &input.body)?;
            if let Some(o) = input.body.as_object_mut() {
                o.remove("AmazonProvidedIpv6CidrBlock");
                if let Some(set) = ipv6 {
                    o.insert("Ipv6CidrBlockAssociationSet".into(), set);
                }
            }
        }
        if meta.name == "CreateSubnet" {
            common::refuse(
                &input.body,
                &["Ipv6IpamPoolId", "Ipv4IpamPoolId", "Ipv6Native"],
            )?;
            if let Some(block) = input.body["Ipv6CidrBlock"].as_str().map(str::to_string) {
                let vpc = common::text(&input.body, "VpcId");
                let entry = self.new_subnet_ipv6(ctx, &vpc, &block)?;
                if let Some(o) = input.body.as_object_mut() {
                    o.remove("Ipv6CidrBlock");
                    o.insert("Ipv6CidrBlockAssociationSet".into(), json!([entry]));
                }
            }
        }
        let out = self.generic.serve(ctx, meta, input).await?;
        if meta.name == "CreateVpc" {
            self.vpc_defaults(ctx)?;
        }
        Ok(out)
    }
}
