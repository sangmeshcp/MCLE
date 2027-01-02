//! Groups, tags, policy versions, access keys, console passwords, service-linked roles, account
//! settings and policy simulation.

use crate::{account, no_such_entity, required, url_encode, Iam};
use mcle_cloud_aws::authz::{evaluate_documents, AwsEvaluator};
use mcle_cloud_aws::{keys, managed, mfa};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, CrudRecord, CrudTarget, Decision, OpInput, RequestContext, Store};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const MAX_POLICY_VERSIONS: usize = 5;
const PAGE: usize = 100;

pub fn stamp(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

pub fn conflict(code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, msg.into()).with_code(code)
}

pub fn exists(msg: String) -> CloudError {
    conflict("EntityAlreadyExists", msg)
}

pub fn array(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

/// A stored record as IAM returns it.
pub fn view(r: &CrudRecord) -> Value {
    let mut b = r.body.clone();
    if let Some(o) = b.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
        o.insert("CreateDate".into(), json!(stamp(r.created)));
    }
    b
}

/// One page of `items` under `member`, honouring `MaxItems` and `Marker`.
pub fn page(input: &OpInput, member: &str, items: Vec<Value>) -> Value {
    let size = input
        .body_str("MaxItems")
        .and_then(|n| n.parse().ok())
        .filter(|n| (1..=1000).contains(n))
        .unwrap_or(PAGE);
    let start: usize = input
        .body_str("Marker")
        .and_then(|m| m.parse().ok())
        .unwrap_or(0);
    let end = start.saturating_add(size);
    let more = items.len() > end;
    let shown: Vec<Value> = items.into_iter().skip(start).take(size).collect();
    let mut out = json!({ member: shown, "IsTruncated": more });
    if more {
        out["Marker"] = json!(end.to_string());
    }
    out
}

fn versions(p: &CrudRecord) -> Vec<Value> {
    match p.body["_versions"].as_array() {
        Some(v) => v.clone(),
        None => vec![json!({
            "VersionId": "v1",
            "CreateDate": stamp(p.created),
            "Document": p.body["_PolicyDocument"],
        })],
    }
}

fn managed_view(p: &managed::Managed, attached: usize) -> Value {
    // A stable id in the form AWS gives them.
    let hash = p.name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    json!({
        "PolicyName": p.name,
        "PolicyId": format!("ANPA0{hash:016X}"),
        "Arn": p.arn(),
        "Path": p.path,
        "DefaultVersionId": "v1",
        "AttachmentCount": attached,
        "PermissionsBoundaryUsageCount": 0,
        "IsAttachable": true,
        "CreateDate": stamp(OffsetDateTime::UNIX_EPOCH),
        "UpdateDate": stamp(OffsetDateTime::UNIX_EPOCH),
    })
}

/// The id a simulation gives the policy behind an evaluator label (`<arn>#<sid>` or
/// `user/ann/inline/p#<sid>`).
fn source_policy(label: &str) -> String {
    let policy = label.rsplit_once('#').map_or(label, |(p, _)| p);
    match policy.split('/').collect::<Vec<_>>()[..] {
        [kind, name, "inline", p] => format!("{kind}_{name}_{p}"),
        _ => policy.rsplit('/').next().unwrap_or_default().to_string(),
    }
}

/// The name AWS gives the service-linked role of `service`.
fn linked_role_name(service: &str) -> String {
    let label = service.trim_end_matches(".amazonaws.com");
    let known = match label {
        "autoscaling" => "AutoScaling",
        "cloudtrail" => "CloudTrail",
        "dax" => "DAX",
        "dynamodb.application-autoscaling" => "ApplicationAutoScaling_DynamoDBTable",
        "ecs" => "ECS",
        "ecs.application-autoscaling" => "ApplicationAutoScaling_ECSService",
        "eks" => "AmazonEKS",
        "eks-fargate" => "AmazonEKSForFargate",
        "eks-nodegroup" => "AmazonEKSNodegroup",
        "elasticache" => "ElastiCache",
        "elasticbeanstalk" => "ElasticBeanstalk",
        "elasticloadbalancing" => "ElasticLoadBalancing",
        "es" => "AmazonElasticsearchService",
        "guardduty" => "AmazonGuardDuty",
        "inspector" => "AmazonInspector",
        "inspector2" => "AmazonInspector2",
        "lambda.application-autoscaling" => "ApplicationAutoScaling_LambdaConcurrency",
        "logger.cloudfront" => "CloudFrontLogger",
        "opensearchservice" => "AmazonOpenSearchService",
        "ops.apigateway" => "APIGateway",
        "rds" => "RDS",
        "rds.application-autoscaling" => "ApplicationAutoScaling_RDSCluster",
        "replicator.lambda" => "LambdaReplicator",
        "spot" => "EC2Spot",
        "spotfleet" => "EC2SpotFleet",
        "ssm" => "AmazonSSM",
        "transitgateway" => "VPCTransitGateway",
        _ => "",
    };
    let suffix = match known {
        "" => label
            .split(['.', '-'])
            .map(|w| {
                let mut c = w.chars();
                c.next()
                    .map(|f| f.to_uppercase().chain(c).collect::<String>())
                    .unwrap_or_default()
            })
            .collect(),
        k => k.to_string(),
    };
    format!("AWSServiceRoleFor{suffix}")
}

impl Iam {
    fn account_settings(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "aws-iam-account")
    }

    pub(crate) fn setting(&self, ctx: &RequestContext, name: &str) -> Option<Value> {
        self.account_settings()
            .get(&ctx.sandbox, &format!("{}/{name}", account(ctx)))
    }

    fn set(&self, ctx: &RequestContext, name: &str, v: Option<Value>) -> Result<(), CloudError> {
        let key = format!("{}/{name}", account(ctx));
        match v {
            Some(v) => self.account_settings().put(&ctx.sandbox, &key, &v)?,
            None => {
                self.account_settings().delete(&ctx.sandbox, &key);
            }
        }
        Ok(())
    }

    pub fn all(&self, ctx: &RequestContext, kind: &str) -> Vec<CrudRecord> {
        let account = account(ctx);
        let mut v = self.generic.engine().list(&ctx.sandbox, kind, &account);
        v.retain(|r| r.parent == account);
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    fn members(&self, ctx: &RequestContext, group: &str) -> Vec<CrudRecord> {
        let mut v = self.all(ctx, "user");
        v.retain(|u| array(&u.body["_groups"]).iter().any(|g| g == group));
        v
    }

    /// How many users, groups and roles `arn` is attached to.
    fn attachments(&self, ctx: &RequestContext, arn: &str) -> usize {
        ["user", "group", "role"]
            .iter()
            .flat_map(|k| self.all(ctx, k))
            .filter(|r| array(&r.body["_attached"]).iter().any(|a| a == arn))
            .count()
    }

    /// The customer managed policy `arn`; AWS managed ones cannot be changed.
    fn own_policy(&self, ctx: &RequestContext, arn: &str) -> Result<CrudRecord, CloudError> {
        self.policy(ctx, arn)?.ok_or_else(|| {
            CloudError::new(
                ErrorKind::AccessDenied,
                format!("Policy {arn} is an AWS managed policy and cannot be changed."),
            )
            .with_code("AccessDenied")
        })
    }

    pub fn get_managed_policy(&self, ctx: &RequestContext, arn: &str) -> Result<Value, CloudError> {
        let p = managed::find(arn.rsplit('/').next().unwrap_or_default())
            .ok_or_else(|| no_such_entity(format!("Policy {arn} was not found.")))?;
        Ok(json!({ "Policy": managed_view(p, self.attachments(ctx, &p.arn())) }))
    }

    pub fn list_policies(&self, ctx: &RequestContext, input: &OpInput) -> Value {
        let scope = input.body_str("Scope").unwrap_or("All");
        let prefix = input.body_str("PathPrefix").unwrap_or("/");
        let mut items = Vec::new();
        if scope != "AWS" {
            items.extend(self.all(ctx, "policy").iter().map(|p| {
                let mut v = view(p);
                v["UpdateDate"] = json!(stamp(p.updated));
                v
            }));
        }
        if scope != "Local" {
            items.extend(
                managed::ALL
                    .iter()
                    .map(|p| managed_view(p, self.attachments(ctx, &p.arn()))),
            );
        }
        items.retain(|p| {
            p["Path"].as_str().unwrap_or("/").starts_with(prefix)
                && (input.body_str("OnlyAttached") != Some("true")
                    || p["AttachmentCount"].as_i64().unwrap_or(0) > 0)
        });
        page(input, "Policies", items)
    }

    /// The record a tag operation names.
    fn tagged(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<CrudRecord, CloudError> {
        if op.contains("Policy") {
            return self.own_policy(ctx, required(input, "PolicyArn")?);
        }
        if op.contains("OpenIDConnectProvider") {
            return self.oidc_provider(ctx, input);
        }
        let (kind, field) = if op.contains("InstanceProfile") {
            ("instance_profile", "InstanceProfileName")
        } else if op.contains("User") {
            ("user", "UserName")
        } else {
            ("role", "RoleName")
        };
        self.load(ctx, kind, required(input, field)?)
    }

    fn oidc_provider(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<CrudRecord, CloudError> {
        let arn = required(input, "OpenIDConnectProviderArn")?;
        arn.split_once(":oidc-provider/")
            .and_then(|(_, name)| self.load(ctx, "oidc_provider", name).ok())
            .filter(|r| r.body["Arn"].as_str().is_none_or(|a| a == arn))
            .ok_or_else(|| {
                no_such_entity(format!("OpenIDConnect Provider not found for arn {arn}"))
            })
    }

    /// Gives a user or group a new name, path or both.
    fn rename(
        &self,
        ctx: &RequestContext,
        kind: &str,
        rec: CrudRecord,
        name: &str,
        path: Option<&str>,
    ) -> Result<CrudRecord, CloudError> {
        let field = if kind == "user" {
            "UserName"
        } else {
            "GroupName"
        };
        let account = account(ctx);
        let mut body = rec.body.clone();
        let path = path.or(body["Path"].as_str()).unwrap_or("/").to_string();
        let head = body["Arn"]
            .as_str()
            .and_then(|a| a.split_once(&format!(":{kind}/")))
            .map_or_else(|| format!("arn:aws:iam::{account}"), |(h, _)| h.to_string());
        body["Arn"] = json!(format!("{head}:{kind}{path}{name}"));
        body["Path"] = json!(path);
        body[field] = json!(name);
        let engine = self.generic.engine();
        let mut moved = rec.clone();
        if name != rec.name {
            if self.load(ctx, kind, name).is_ok() {
                return Err(exists(format!(
                    "{} with name {name} already exists.",
                    if kind == "user" { "User" } else { "Group" }
                )));
            }
            moved.id = format!("{account}/{name}");
            moved.name = name.to_string();
        }
        let moved = engine.replace(&ctx.sandbox, moved, body)?;
        if name != rec.name {
            engine.delete(&ctx.sandbox, kind, &rec.id);
        }
        Ok(moved)
    }

    fn simulate(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        principal: Option<&str>,
    ) -> Result<Value, CloudError> {
        let parse = |field: &str| -> Result<Vec<(String, Value)>, CloudError> {
            array(&input.body[field])
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    d.as_str()
                        .and_then(|d| serde_json::from_str(d).ok())
                        .map(|d| (format!("{field}.{}", i + 1), d))
                        .ok_or_else(|| {
                            CloudError::invalid("Syntax errors in policy.")
                                .with_code("InvalidInput")
                        })
                })
                .collect()
        };
        let mut docs = parse("PolicyInputList")?;
        let mut limit = parse("PermissionsBoundaryPolicyInputList")?;
        if let Some(arn) = principal {
            let kind = arn.split(':').nth(5).and_then(|r| r.split('/').next());
            let name = arn.rsplit('/').next().unwrap_or_default();
            let (own, boundary) = kind
                .filter(|k| matches!(*k, "user" | "group" | "role"))
                .and_then(|k| {
                    AwsEvaluator::new(&self.host).principal_documents(
                        &ctx.sandbox,
                        &account(ctx),
                        k,
                        name,
                    )
                })
                .ok_or_else(|| no_such_entity(format!("Entity {arn} cannot be found.")))?;
            docs.extend(own);
            if limit.is_empty() {
                limit.extend(boundary);
            }
        }
        let mut context = BTreeMap::new();
        for e in array(&input.body["ContextEntries"]) {
            // The evaluator holds one value per key.
            if let (Some(k), Some(v)) = (
                e["ContextKeyName"].as_str(),
                e["ContextKeyValues"][0].as_str(),
            ) {
                context.insert(k.to_string(), v.to_string());
            }
        }
        let actions = array(&input.body["ActionNames"]);
        if actions.is_empty() {
            required(input, "ActionNames")?;
        }
        let mut resources = array(&input.body["ResourceArns"]);
        if resources.is_empty() {
            resources.push(json!("*"));
        }
        let mut results = Vec::new();
        for action in actions.iter().filter_map(Value::as_str) {
            for resource in resources.iter().filter_map(Value::as_str) {
                let verdict = |docs: &[(String, Value)]| match evaluate_documents(
                    docs,
                    action,
                    Some(resource),
                    &context,
                ) {
                    Decision::Allow { matched } => ("allowed", matched),
                    Decision::Deny { reason, matched } if reason == "explicit deny" => {
                        ("explicitDeny", matched)
                    }
                    Decision::Deny { .. } => ("implicitDeny", vec![]),
                };
                let (mut decision, matched) = verdict(&docs);
                let mut result = json!({
                    "EvalActionName": action,
                    "EvalResourceName": resource,
                    "MissingContextValues": [],
                    "MatchedStatements": matched.iter().map(|m| json!({
                        "SourcePolicyId": source_policy(m),
                        "SourcePolicyType": "IAM Policy",
                    })).collect::<Vec<_>>(),
                });
                if !limit.is_empty() {
                    let (cap, _) = verdict(&limit);
                    if cap == "explicitDeny" || decision == "allowed" {
                        decision = cap;
                    }
                    result["PermissionsBoundaryDecisionDetail"] =
                        json!({"AllowedByPermissionsBoundary": cap == "allowed"});
                }
                result["EvalDecision"] = json!(decision);
                results.push(result);
            }
        }
        Ok(page(input, "EvaluationResults", results))
    }

    pub fn more(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let engine = self.generic.engine();
        Ok(match op {
            "GetGroup" => {
                let name = required(input, "GroupName")?;
                let group = self.load(ctx, "group", name)?;
                let users = self.members(ctx, name).iter().map(view).collect();
                let mut out = page(input, "Users", users);
                out["Group"] = view(&group);
                out
            }
            "ListGroups" => {
                let prefix = input.body_str("PathPrefix").unwrap_or("/");
                let mut groups: Vec<Value> = self.all(ctx, "group").iter().map(view).collect();
                groups.retain(|g| g["Path"].as_str().unwrap_or("/").starts_with(prefix));
                page(input, "Groups", groups)
            }
            "DeleteGroup" => {
                let name = required(input, "GroupName")?;
                let group = self.load(ctx, "group", name)?;
                let refused = if !self.members(ctx, name).is_empty() {
                    Some("must remove users from group first")
                } else if !array(&group.body["_attached"]).is_empty() {
                    Some("must detach all policies first")
                } else if group.body["_inline"]
                    .as_object()
                    .is_some_and(|m| !m.is_empty())
                {
                    Some("must delete policies first")
                } else {
                    None
                };
                if let Some(why) = refused {
                    return Err(conflict(
                        "DeleteConflict",
                        format!("Cannot delete entity, {why}."),
                    ));
                }
                engine.delete(&ctx.sandbox, "group", &group.id);
                json!({})
            }
            "UpdateGroup" => {
                let old = required(input, "GroupName")?;
                let rec = self.load(ctx, "group", old)?;
                let name = input.body_str("NewGroupName").unwrap_or(old);
                self.rename(ctx, "group", rec, name, input.body_str("NewPath"))?;
                if name != old {
                    for user in self.members(ctx, old) {
                        let mut body = user.body.clone();
                        let groups: Vec<Value> = array(&body["_groups"])
                            .into_iter()
                            .map(|g| if g == old { json!(name) } else { g })
                            .collect();
                        body["_groups"] = Value::Array(groups);
                        self.save(ctx, user, body)?;
                    }
                }
                json!({})
            }
            "AddUserToGroup" | "RemoveUserFromGroup" => {
                let group = required(input, "GroupName")?;
                self.load(ctx, "group", group)?;
                let user = self.load(ctx, "user", required(input, "UserName")?)?;
                let mut body = user.body.clone();
                let mut groups = array(&body["_groups"]);
                let member = groups.iter().any(|g| g == group);
                if op == "RemoveUserFromGroup" {
                    if !member {
                        return Err(no_such_entity(format!(
                            "User {} is not in group {group}.",
                            user.name
                        )));
                    }
                    groups.retain(|g| g != group);
                } else if !member {
                    groups.push(json!(group));
                }
                body["_groups"] = Value::Array(groups);
                self.save(ctx, user, body)?;
                json!({})
            }
            "ListGroupsForUser" => {
                let user = self.load(ctx, "user", required(input, "UserName")?)?;
                let groups = array(&user.body["_groups"])
                    .iter()
                    .filter_map(Value::as_str)
                    .filter_map(|g| self.load(ctx, "group", g).ok())
                    .map(|g| view(&g))
                    .collect();
                page(input, "Groups", groups)
            }
            "UpdateUser" => {
                let old = required(input, "UserName")?;
                let rec = self.load(ctx, "user", old)?;
                let name = input.body_str("NewUserName").unwrap_or(old);
                let user = self.rename(ctx, "user", rec, name, input.body_str("NewPath"))?;
                for mut key in keys::for_user(&self.host, &account(ctx), old) {
                    key.user_name = name.to_string();
                    key.arn = user.body["Arn"].as_str().unwrap_or_default().to_string();
                    keys::put(&self.host, &key);
                }
                json!({})
            }
            "UpdateRoleDescription" => {
                let rec = self.load(ctx, "role", required(input, "RoleName")?)?;
                let mut body = rec.body.clone();
                body["Description"] = json!(required(input, "Description")?);
                let rec = engine.replace(&ctx.sandbox, rec, body)?;
                json!({ "Role": view(&rec) })
            }
            "TagRole"
            | "TagUser"
            | "TagPolicy"
            | "TagInstanceProfile"
            | "TagOpenIDConnectProvider" => {
                let rec = self.tagged(ctx, op, input)?;
                let mut body = rec.body.clone();
                let mut tags = array(&body["Tags"]);
                for t in array(&input.body["Tags"]) {
                    match tags.iter_mut().find(|x| x["Key"] == t["Key"]) {
                        Some(old) => *old = t,
                        None => tags.push(t),
                    }
                }
                if tags.len() > 50 {
                    return Err(conflict(
                        "LimitExceeded",
                        "The number of tags has reached the maximum limit.",
                    ));
                }
                body["Tags"] = Value::Array(tags);
                self.save(ctx, rec, body)?;
                json!({})
            }
            "UntagRole"
            | "UntagUser"
            | "UntagPolicy"
            | "UntagInstanceProfile"
            | "UntagOpenIDConnectProvider" => {
                let rec = self.tagged(ctx, op, input)?;
                let mut body = rec.body.clone();
                let gone = array(&input.body["TagKeys"]);
                let mut tags = array(&body["Tags"]);
                tags.retain(|t| !gone.contains(&t["Key"]));
                body["Tags"] = Value::Array(tags);
                self.save(ctx, rec, body)?;
                json!({})
            }
            "ListRoleTags" | "ListUserTags" | "ListPolicyTags" | "ListInstanceProfileTags" => {
                let tags = match input.body_str("PolicyArn") {
                    Some(arn) if arn.contains(":iam::aws:policy/") => {
                        self.policy(ctx, arn)?;
                        vec![]
                    }
                    _ => array(&self.tagged(ctx, op, input)?.body["Tags"]),
                };
                page(input, "Tags", tags)
            }
            "GetPolicyVersion" | "ListPolicyVersions" => {
                let arn = required(input, "PolicyArn")?;
                let (all, default) = match self.policy(ctx, arn)? {
                    Some(p) => (
                        versions(&p),
                        p.body["DefaultVersionId"]
                            .as_str()
                            .unwrap_or("v1")
                            .to_string(),
                    ),
                    None => {
                        let doc = managed::find(arn.rsplit('/').next().unwrap_or_default())
                            .map(|p| p.document().to_string());
                        (
                            vec![json!({
                                "VersionId": "v1",
                                "CreateDate": stamp(OffsetDateTime::UNIX_EPOCH),
                                "Document": doc,
                            })],
                            "v1".to_string(),
                        )
                    }
                };
                let shown = |v: &Value| {
                    json!({
                        "VersionId": v["VersionId"],
                        "CreateDate": v["CreateDate"],
                        "IsDefaultVersion": v["VersionId"] == default.as_str(),
                    })
                };
                if op == "ListPolicyVersions" {
                    page(input, "Versions", all.iter().rev().map(shown).collect())
                } else {
                    let id = required(input, "VersionId")?;
                    let v = all.iter().find(|v| v["VersionId"] == id).ok_or_else(|| {
                        no_such_entity(format!("Policy {arn} version {id} does not exist."))
                    })?;
                    let mut out = shown(v);
                    out["Document"] = json!(url_encode(v["Document"].as_str().unwrap_or("{}")));
                    json!({ "PolicyVersion": out })
                }
            }
            "CreatePolicyVersion" => {
                let doc = required(input, "PolicyDocument")?;
                if serde_json::from_str::<Value>(doc).is_err() {
                    return Err(CloudError::invalid("Syntax errors in policy.")
                        .with_code("MalformedPolicyDocument"));
                }
                let rec = self.own_policy(ctx, required(input, "PolicyArn")?)?;
                let mut all = versions(&rec);
                if all.len() >= MAX_POLICY_VERSIONS {
                    return Err(conflict("LimitExceeded", "A managed policy can have up to 5 versions. Before you create a new version, you must delete an existing version."));
                }
                // Numbers are never reused, even after the newest version is deleted.
                let next = rec.body["_next_version"].as_u64().unwrap_or(2);
                let id = format!("v{next}");
                let created = stamp(self.host.clock.now());
                let default = input.body_str("SetAsDefault") == Some("true");
                all.push(json!({"VersionId": id, "CreateDate": created, "Document": doc}));
                let mut body = rec.body.clone();
                body["_versions"] = Value::Array(all);
                body["_next_version"] = json!(next + 1);
                if default {
                    body["DefaultVersionId"] = json!(id);
                    body["_PolicyDocument"] = json!(doc);
                }
                self.save(ctx, rec, body)?;
                json!({"PolicyVersion": {
                    "VersionId": id, "IsDefaultVersion": default, "CreateDate": created,
                }})
            }
            "SetDefaultPolicyVersion" | "DeletePolicyVersion" => {
                let arn = required(input, "PolicyArn")?;
                let id = required(input, "VersionId")?;
                let rec = self.own_policy(ctx, arn)?;
                let mut all = versions(&rec);
                let doc = all
                    .iter()
                    .find(|v| v["VersionId"] == id)
                    .map(|v| v["Document"].clone())
                    .ok_or_else(|| {
                        no_such_entity(format!("Policy {arn} version {id} does not exist."))
                    })?;
                let mut body = rec.body.clone();
                if op == "SetDefaultPolicyVersion" {
                    body["DefaultVersionId"] = json!(id);
                    body["_PolicyDocument"] = doc;
                } else if body["DefaultVersionId"] == id {
                    return Err(conflict(
                        "DeleteConflict",
                        "Cannot delete the default version of a policy.",
                    ));
                } else {
                    all.retain(|v| v["VersionId"] != id);
                }
                body["_versions"] = Value::Array(all);
                self.save(ctx, rec, body)?;
                json!({})
            }
            "UpdateAccessKey" | "GetAccessKeyLastUsed" => {
                let id = required(input, "AccessKeyId")?;
                let mut key = keys::lookup(&self.host, id)
                    .filter(|k| {
                        k.account == account(ctx)
                            && input.body_str("UserName").is_none_or(|u| u == k.user_name)
                    })
                    .ok_or_else(|| {
                        no_such_entity(format!("The Access Key with id {id} cannot be found."))
                    })?;
                if op == "GetAccessKeyLastUsed" {
                    // A key that never signed a request has no date.
                    let used = match keys::last_use(&self.host, id) {
                        Some(u) => {
                            json!({"LastUsedDate": u.date, "ServiceName": u.service, "Region": u.region})
                        }
                        None => json!({"ServiceName": "N/A", "Region": "N/A"}),
                    };
                    return Ok(json!({"UserName": key.user_name, "AccessKeyLastUsed": used}));
                }
                let status = required(input, "Status")?;
                if !matches!(status, "Active" | "Inactive") {
                    return Err(CloudError::invalid(format!("1 validation error detected: Value '{status}' at 'status' failed to satisfy constraint: Member must satisfy enum value set: [Active, Inactive]")).with_code("ValidationError"));
                }
                key.status = status.to_string();
                keys::put(&self.host, &key);
                json!({})
            }
            "CreateLoginProfile" | "GetLoginProfile" | "UpdateLoginProfile"
            | "DeleteLoginProfile" => {
                let name = required(input, "UserName")?;
                let rec = self.load(ctx, "user", name)?;
                let mut body = rec.body.clone();
                let mut profile = body["_login"].clone();
                let create = op == "CreateLoginProfile";
                if create != profile.is_null() {
                    return Err(match create {
                        true => exists(format!("Login Profile for user {name} already exists.")),
                        false => no_such_entity(format!(
                            "Login Profile for User {name} cannot be found."
                        )),
                    });
                }
                if op == "GetLoginProfile" {
                    return Ok(json!({ "LoginProfile": profile }));
                }
                // There is no console to sign in to; only a salted hash is kept, for ChangePassword.
                if let Some(password) = input.body_str("Password") {
                    body["_password"] = crate::remainders::hashed(password)?;
                }
                if create {
                    required(input, "Password")?;
                    profile = json!({
                        "UserName": name,
                        "CreateDate": stamp(self.host.clock.now()),
                        "PasswordResetRequired": false,
                    });
                }
                if let Some(reset) = input.body_str("PasswordResetRequired") {
                    profile["PasswordResetRequired"] = json!(reset == "true");
                }
                if op == "DeleteLoginProfile" {
                    body["_password"] = Value::Null;
                }
                body["_login"] = match op {
                    "DeleteLoginProfile" => Value::Null,
                    _ => profile.clone(),
                };
                self.save(ctx, rec, body)?;
                match create {
                    true => json!({ "LoginProfile": profile }),
                    false => json!({}),
                }
            }
            "CreateServiceLinkedRole" => {
                let service = required(input, "AWSServiceName")?;
                let mut name = linked_role_name(service);
                if let Some(suffix) = input.body_str("CustomSuffix") {
                    name = format!("{name}_{suffix}");
                }
                let account = account(ctx);
                let path = format!("/aws-service-role/{service}/");
                let trust = json!({"Version": "2012-10-17", "Statement": [{
                    "Effect": "Allow", "Principal": {"Service": service}, "Action": "sts:AssumeRole",
                }]});
                let mut body = json!({
                    "RoleName": name,
                    "RoleId": format!("AROA{}", self.host.ids.pick_alphabet(17, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567")),
                    "Arn": format!("arn:aws:iam::{account}:role{path}{name}"),
                    "Path": path,
                    "MaxSessionDuration": 3600,
                    "AssumeRolePolicyDocument": trust.to_string(),
                });
                if let Some(d) = input.body_str("Description") {
                    body["Description"] = json!(d);
                }
                let target = CrudTarget {
                    id: format!("{account}/{name}"),
                    name: name.clone(),
                    parent: account,
                };
                let rec = engine
                    .create(&ctx.sandbox, "role", &target, body)?
                    .ok_or_else(|| {
                        CloudError::invalid(format!("Service role name {name} has been taken in this account, please try a different suffix."))
                            .with_code("InvalidInput")
                    })?;
                json!({ "Role": view(&rec) })
            }
            "DeleteServiceLinkedRole" => {
                let name = required(input, "RoleName")?;
                let rec = self.load(ctx, "role", name)?;
                let path = rec.body["Path"].as_str().unwrap_or_default().to_string();
                if !path.starts_with("/aws-service-role/") {
                    return Err(CloudError::invalid(format!(
                        "Role {name} is not a service-linked role."
                    ))
                    .with_code("InvalidInput"));
                }
                engine.delete(&ctx.sandbox, "role", &rec.id);
                json!({"DeletionTaskId": format!("task{path}{name}/{}", self.host.ids.uuid())})
            }
            "GetServiceLinkedRoleDeletionStatus" => {
                let id = required(input, "DeletionTaskId")?;
                if !id.starts_with("task/aws-service-role/") {
                    return Err(no_such_entity(format!("Task {id} cannot be found.")));
                }
                json!({"Status": "SUCCEEDED"})
            }
            "UpdateOpenIDConnectProviderThumbprint"
            | "AddClientIDToOpenIDConnectProvider"
            | "RemoveClientIDFromOpenIDConnectProvider" => {
                let rec = self.oidc_provider(ctx, input)?;
                let mut body = rec.body.clone();
                if op.starts_with("Update") {
                    body["ThumbprintList"] = Value::Array(array(&input.body["ThumbprintList"]));
                } else {
                    let id = required(input, "ClientID")?;
                    let mut ids = array(&body["ClientIDList"]);
                    ids.retain(|c| c != id);
                    if op.starts_with("Add") {
                        ids.push(json!(id));
                    }
                    body["ClientIDList"] = Value::Array(ids);
                }
                self.save(ctx, rec, body)?;
                json!({})
            }
            "CreateAccountAlias" | "DeleteAccountAlias" => {
                let alias = required(input, "AccountAlias")?;
                let held = self.setting(ctx, "alias").is_some_and(|a| a == alias);
                if op == "CreateAccountAlias" {
                    if held {
                        return Err(exists(format!("The account alias {alias} already exists.")));
                    }
                    self.set(ctx, "alias", Some(json!(alias)))?;
                } else if held {
                    self.set(ctx, "alias", None)?;
                } else {
                    return Err(no_such_entity(format!(
                        "The Account Alias {alias} cannot be found."
                    )));
                }
                json!({})
            }
            "ListAccountAliases" => page(
                input,
                "AccountAliases",
                self.setting(ctx, "alias").into_iter().collect(),
            ),
            "UpdateAccountPasswordPolicy" => {
                let mut p = Map::new();
                for f in [
                    "RequireSymbols",
                    "RequireNumbers",
                    "RequireUppercaseCharacters",
                    "RequireLowercaseCharacters",
                    "AllowUsersToChangePassword",
                ] {
                    p.insert(f.into(), json!(input.body_str(f) == Some("true")));
                }
                p.insert(
                    "MinimumPasswordLength".into(),
                    json!(input.body_str("MinimumPasswordLength").unwrap_or("6")),
                );
                for f in ["MaxPasswordAge", "PasswordReusePrevention", "HardExpiry"] {
                    if let Some(v) = input.body_str(f) {
                        p.insert(f.into(), json!(v));
                    }
                }
                p.insert(
                    "ExpirePasswords".into(),
                    json!(p.get("MaxPasswordAge").is_some_and(|a| a != "0")),
                );
                self.set(ctx, "password-policy", Some(Value::Object(p)))?;
                json!({})
            }
            "GetAccountPasswordPolicy" | "DeleteAccountPasswordPolicy" => {
                let policy = self.setting(ctx, "password-policy").ok_or_else(|| {
                    no_such_entity(format!(
                        "The Password Policy with domain name {} cannot be found.",
                        account(ctx)
                    ))
                })?;
                if op.starts_with("Delete") {
                    self.set(ctx, "password-policy", None)?;
                    return Ok(json!({}));
                }
                json!({ "PasswordPolicy": policy })
            }
            "SetSecurityTokenServicePreferences" => {
                let v = required(input, "GlobalEndpointTokenVersion")?;
                if !matches!(v, "v1Token" | "v2Token") {
                    return Err(CloudError::invalid(format!("1 validation error detected: Value '{v}' at 'globalEndpointTokenVersion' failed to satisfy constraint: Member must satisfy enum value set: [v1Token, v2Token]")).with_code("ValidationError"));
                }
                self.set(ctx, "token-version", Some(json!(v)))?;
                json!({})
            }
            "GetAccountSummary" => {
                let count = |kind: &str| self.all(ctx, kind).len();
                let token = match self.setting(ctx, "token-version") {
                    Some(v) if v == "v2Token" => 2,
                    _ => 1,
                };
                let devices = mfa::list(&self.host, &ctx.sandbox, &account(ctx));
                let in_use = devices.iter().filter(|d| d.user_id.is_some()).count();
                let certificates =
                    Store::<Value>::new(self.host.state.clone(), "aws-iam-server-cert")
                        .list(&ctx.sandbox, &format!("{}/", account(ctx)))
                        .len();
                // Rendered as a map: see `dispatch`.
                let entries: Vec<Value> = [
                    ("Users", count("user")),
                    ("Groups", count("group")),
                    ("Roles", count("role")),
                    ("Policies", count("policy")),
                    ("InstanceProfiles", count("instance_profile")),
                    ("Providers", count("oidc_provider")),
                    ("ServerCertificates", certificates),
                    ("MFADevices", devices.len()),
                    ("MFADevicesInUse", in_use),
                    ("AccountMFAEnabled", 0),
                    ("AccountAccessKeysPresent", 0),
                    ("AccountPasswordPresent", 1),
                    ("AccountSigningCertificatesPresent", 0),
                    ("UsersQuota", 5000),
                    ("GroupsQuota", 300),
                    ("RolesQuota", 1000),
                    ("PoliciesQuota", 1500),
                    ("InstanceProfilesQuota", 1000),
                    ("ServerCertificatesQuota", 20),
                    ("GroupsPerUserQuota", 10),
                    ("AccessKeysPerUserQuota", 2),
                    ("SigningCertificatesPerUserQuota", 2),
                    ("AttachedPoliciesPerUserQuota", 10),
                    ("AttachedPoliciesPerGroupQuota", 10),
                    ("AttachedPoliciesPerRoleQuota", 10),
                    ("AssumeRolePolicySizeQuota", 2048),
                    ("UserPolicySizeQuota", 2048),
                    ("GroupPolicySizeQuota", 5120),
                    ("PolicySizeQuota", 6144),
                    ("VersionsPerPolicyQuota", MAX_POLICY_VERSIONS),
                    ("GlobalEndpointTokenVersion", token),
                ]
                .into_iter()
                .map(|(k, v)| json!({"key": k, "value": v}))
                .collect();
                json!({ "SummaryMap": entries })
            }
            "SimulatePrincipalPolicy" => {
                let arn = required(input, "PolicySourceArn")?;
                self.simulate(ctx, input, Some(arn))?
            }
            "SimulateCustomPolicy" => self.simulate(ctx, input, None)?,
            "ChangePassword"
            | "GenerateCredentialReport"
            | "GetCredentialReport"
            | "GetAccountAuthorizationDetails" => return self.remainder(ctx, op, input),
            _ if op.contains("ServiceSpecific") => return self.remainder(ctx, op, input),
            _ => return self.credentials(ctx, op, input),
        })
    }
}
