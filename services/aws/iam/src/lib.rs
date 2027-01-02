#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod credentials;
mod more;
mod pem;
mod remainders;

use mcle_cloud_aws::{authz, keys, query, xml};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

const NS: &str = "https://iam.amazonaws.com/doc/2010-05-08/";

pub struct Iam {
    generic: GenericCrudFacade,
    host: Host,
    /// Held while a role, user or group record is read, changed and written back.
    records: std::sync::Mutex<()>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Iam {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
        records: Default::default(),
    })
}

fn no_such_entity(msg: String) -> CloudError {
    CloudError::new(ErrorKind::NotFound, msg).with_code("NoSuchEntity")
}

fn required<'a>(input: &'a OpInput, field: &str) -> Result<&'a str, CloudError> {
    input.body_str(field).ok_or_else(|| {
        CloudError::invalid(format!("1 validation error detected: Value null at '{field}' failed to satisfy constraint: Member must not be null"))
            .with_code("ValidationError")
    })
}

/// IAM returns policy documents URL-encoded.
fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn account(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Aws { account, .. } => account.clone(),
        _ => "000000000000".into(),
    }
}

/// `(kind, name member)` for an operation acting on a role, a group or a user.
fn principal_kind(op: &str) -> (&'static str, &'static str) {
    if op.contains("Group") {
        ("group", "GroupName")
    } else if op.contains("User") || op.contains("AccessKey") {
        ("user", "UserName")
    } else {
        ("role", "RoleName")
    }
}

impl Iam {
    fn load(&self, ctx: &RequestContext, kind: &str, name: &str) -> Result<CrudRecord, CloudError> {
        self.generic
            .engine()
            .get(&ctx.sandbox, kind, &format!("{}/{name}", account(ctx)))
            .ok_or_else(|| no_such_entity(format!("The {kind} with name {name} cannot be found.")))
    }

    fn save(&self, ctx: &RequestContext, rec: CrudRecord, body: Value) -> Result<(), CloudError> {
        self.generic
            .engine()
            .replace(&ctx.sandbox, rec, body)
            .map(|_| ())
    }

    fn policy(&self, ctx: &RequestContext, arn: &str) -> Result<Option<CrudRecord>, CloudError> {
        let name = arn.rsplit('/').next().unwrap_or_default();
        if arn.contains(":iam::aws:policy/") {
            return authz::managed_policy(name).map(|_| None).ok_or_else(|| {
                no_such_entity(format!("Policy {arn} does not exist or is not attachable."))
            });
        }
        self.generic
            .engine()
            .get(&ctx.sandbox, "policy", &format!("{}/{name}", account(ctx)))
            .map(Some)
            .ok_or_else(|| {
                no_such_entity(format!("Policy {arn} does not exist or is not attachable."))
            })
    }

    /// An instance profile as IAM returns it, with its roles expanded.
    fn profile_view(&self, ctx: &RequestContext, p: &CrudRecord) -> Value {
        let mut v = p.body.clone();
        let roles: Vec<Value> = p
            .body
            .get("_roles")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|r| r.as_str())
            .filter_map(|r| self.load(ctx, "role", r).ok())
            .map(|r| {
                let mut b = r.body.clone();
                b["CreateDate"] = json!(r.created.format(&Rfc3339).unwrap_or_default());
                if let Some(o) = b.as_object_mut() {
                    o.retain(|k, _| !k.starts_with('_'));
                }
                b
            })
            .collect();
        if let Some(o) = v.as_object_mut() {
            o.retain(|k, _| !k.starts_with('_'));
            o.insert("Roles".into(), Value::Array(roles));
            o.insert(
                "CreateDate".into(),
                json!(p.created.format(&Rfc3339).unwrap_or_default()),
            );
        }
        v
    }

    fn bump_attachments(
        &self,
        ctx: &RequestContext,
        rec: Option<CrudRecord>,
        delta: i64,
    ) -> Result<(), CloudError> {
        if let Some(p) = rec {
            let mut body = p.body.clone();
            let n = body
                .get("AttachmentCount")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                + delta;
            body["AttachmentCount"] = json!(n.max(0));
            self.save(ctx, p, body)?;
        }
        Ok(())
    }

    fn federation(&self, ctx: &RequestContext, op: &str) -> Result<Value, CloudError> {
        use mcle_cloud_aws::federation;
        let Scope::Aws { account, .. } = &ctx.scope else {
            return Err(CloudError::internal("not an AWS request"));
        };
        let current = federation::of(&self.host, &ctx.sandbox, account);
        let enabled = current.as_ref().is_some_and(|i| i.enabled);
        let disabled = || {
            more::conflict(
                "FeatureDisabled",
                "Outbound web identity federation is not enabled for this account",
            )
            .with_status(404)
        };
        let describe = |i: &federation::Issuer| federation::url(&ctx.public_base_url, &i.id);
        Ok(match op {
            "EnableOutboundWebIdentityFederation" => {
                if enabled {
                    return Err(more::conflict(
                        "FeatureEnabled",
                        "Outbound web identity federation is already enabled",
                    ));
                }
                let issuer = federation::set(&self.host, &ctx.sandbox, account, true)?;
                json!({"IssuerIdentifier": describe(&issuer)})
            }
            "DisableOutboundWebIdentityFederation" => {
                if !enabled {
                    return Err(disabled());
                }
                federation::set(&self.host, &ctx.sandbox, account, false)?;
                json!({})
            }
            _ => {
                let issuer = current.ok_or_else(disabled)?;
                json!({"IssuerIdentifier": describe(&issuer), "JwtVendingEnabled": issuer.enabled})
            }
        })
    }

    fn custom(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let (kind, name_field) = principal_kind(op);
        if op.ends_with("OutboundWebIdentityFederation")
            || op == "GetOutboundWebIdentityFederationInfo"
        {
            return self.federation(ctx, op);
        }
        Ok(match op {
            "AttachRolePolicy" | "AttachGroupPolicy" | "AttachUserPolicy" | "DetachRolePolicy"
            | "DetachGroupPolicy" | "DetachUserPolicy" => {
                let name = required(input, name_field)?;
                let arn = required(input, "PolicyArn")?;
                let rec = self.load(ctx, kind, name)?;
                let policy = self.policy(ctx, arn)?;
                let mut body = rec.body.clone();
                let mut attached: Vec<Value> = body
                    .get("_attached")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let present = attached.iter().any(|a| a == arn);
                if op.starts_with("Attach") {
                    if !present {
                        attached.push(json!(arn));
                        self.bump_attachments(ctx, policy, 1)?;
                    }
                } else if present {
                    attached.retain(|a| a != arn);
                    self.bump_attachments(ctx, policy, -1)?;
                } else {
                    return Err(no_such_entity(format!("Policy {arn} was not found.")));
                }
                body["_attached"] = Value::Array(attached);
                self.save(ctx, rec, body)?;
                json!({})
            }
            "ListAttachedRolePolicies"
            | "ListAttachedGroupPolicies"
            | "ListAttachedUserPolicies" => {
                let rec = self.load(ctx, kind, required(input, name_field)?)?;
                let items: Vec<Value> = rec
                    .body
                    .get("_attached")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|a| json!({"PolicyName": a.rsplit('/').next().unwrap_or_default(), "PolicyArn": a}))
                    .collect();
                json!({"AttachedPolicies": items, "IsTruncated": false})
            }
            "PutRolePolicy" | "PutGroupPolicy" | "PutUserPolicy" => {
                let name = required(input, name_field)?;
                let pname = required(input, "PolicyName")?;
                let doc = required(input, "PolicyDocument")?;
                if serde_json::from_str::<Value>(doc).is_err() {
                    return Err(CloudError::invalid("Syntax errors in policy.")
                        .with_code("MalformedPolicyDocument"));
                }
                let rec = self.load(ctx, kind, name)?;
                let mut body = rec.body.clone();
                let mut inline = body
                    .get("_inline")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                inline.insert(pname.to_string(), json!(doc));
                body["_inline"] = Value::Object(inline);
                self.save(ctx, rec, body)?;
                json!({})
            }
            "GetRolePolicy" | "GetGroupPolicy" | "GetUserPolicy" => {
                let name = required(input, name_field)?;
                let pname = required(input, "PolicyName")?;
                let rec = self.load(ctx, kind, name)?;
                let doc = rec
                    .body
                    .pointer(&format!("/_inline/{pname}"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        no_such_entity(format!(
                            "The {kind} policy with name {pname} cannot be found."
                        ))
                    })?;
                let mut out = Map::new();
                out.insert(name_field.into(), json!(name));
                out.insert("PolicyName".into(), json!(pname));
                out.insert("PolicyDocument".into(), json!(url_encode(doc)));
                Value::Object(out)
            }
            "DeleteRolePolicy" | "DeleteGroupPolicy" | "DeleteUserPolicy" => {
                let name = required(input, name_field)?;
                let pname = required(input, "PolicyName")?;
                let rec = self.load(ctx, kind, name)?;
                let mut body = rec.body.clone();
                let removed = body
                    .get_mut("_inline")
                    .and_then(Value::as_object_mut)
                    .and_then(|m| m.remove(pname));
                if removed.is_none() {
                    return Err(no_such_entity(format!(
                        "The {kind} policy with name {pname} cannot be found."
                    )));
                }
                self.save(ctx, rec, body)?;
                json!({})
            }
            "ListRolePolicies" | "ListGroupPolicies" | "ListUserPolicies" => {
                let rec = self.load(ctx, kind, required(input, name_field)?)?;
                let names: Vec<&String> = rec
                    .body
                    .get("_inline")
                    .and_then(Value::as_object)
                    .map(|m| m.keys().collect())
                    .unwrap_or_default();
                json!({"PolicyNames": names, "IsTruncated": false})
            }
            "ListEntitiesForPolicy" => {
                let arn = required(input, "PolicyArn")?;
                self.policy(ctx, arn)?;
                let mut roles = Vec::new();
                let mut users = Vec::new();
                let mut groups = Vec::new();
                for (kind, out, field) in [
                    ("role", &mut roles, "RoleName"),
                    ("user", &mut users, "UserName"),
                    ("group", &mut groups, "GroupName"),
                ] {
                    for r in self
                        .generic
                        .engine()
                        .list(&ctx.sandbox, kind, &account(ctx))
                    {
                        if r.body
                            .get("_attached")
                            .and_then(Value::as_array)
                            .is_some_and(|a| a.iter().any(|x| x == arn))
                        {
                            out.push(json!({ field: r.name, field.replace("Name", "Id"): r.body.get(field.replace("Name", "Id")).cloned().unwrap_or(Value::Null) }));
                        }
                    }
                }
                json!({"PolicyRoles": roles, "PolicyUsers": users, "PolicyGroups": groups, "IsTruncated": false})
            }
            "GetInstanceProfile" => {
                let name = required(input, "InstanceProfileName")?;
                json!({ "InstanceProfile": self.profile_view(ctx, &self.load(ctx, "instance_profile", name)?) })
            }
            "AddRoleToInstanceProfile" | "RemoveRoleFromInstanceProfile" => {
                let profile = self.load(
                    ctx,
                    "instance_profile",
                    required(input, "InstanceProfileName")?,
                )?;
                let role = required(input, "RoleName")?;
                self.load(ctx, "role", role)?;
                let mut body = profile.body.clone();
                let mut roles: Vec<Value> = body
                    .get("_roles")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if op.starts_with("Add") {
                    if !roles.is_empty() {
                        return Err(CloudError::new(
                            ErrorKind::Conflict,
                            "Cannot exceed quota for InstanceSessionsPerInstanceProfile: 1",
                        )
                        .with_code("LimitExceeded"));
                    }
                    roles.push(json!(role));
                } else if roles.iter().any(|r| r == role) {
                    roles.retain(|r| r != role);
                } else {
                    return Err(no_such_entity(format!(
                        "The role with name {role} cannot be found in the instance profile."
                    )));
                }
                body["_roles"] = Value::Array(roles);
                self.save(ctx, profile, body)?;
                json!({})
            }
            "ListInstanceProfilesForRole" => {
                let role = required(input, "RoleName")?;
                self.load(ctx, "role", role)?;
                let items: Vec<Value> = self
                    .generic
                    .engine()
                    .list(&ctx.sandbox, "instance_profile", &account(ctx))
                    .iter()
                    .filter(|p| {
                        p.body
                            .get("_roles")
                            .and_then(Value::as_array)
                            .is_some_and(|r| r.iter().any(|x| x == role))
                    })
                    .map(|p| self.profile_view(ctx, p))
                    .collect();
                json!({"InstanceProfiles": items, "IsTruncated": false})
            }
            "CreateAccessKey" => {
                let name = required(input, "UserName")?;
                let rec = self.load(ctx, "user", name)?;
                let ids = &self.host.ids;
                let key = keys::AccessKey {
                    access_key_id: format!(
                        "AKIA{}",
                        ids.pick_alphabet(16, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567")
                    ),
                    secret_access_key: ids.alnum(40),
                    user_name: name.to_string(),
                    arn: rec
                        .body
                        .get("Arn")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    user_id: rec
                        .body
                        .get("UserId")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    account: account(ctx),
                    status: "Active".into(),
                    create_date: self.host.clock.now().format(&Rfc3339).unwrap_or_default(),
                };
                keys::put(&self.host, &key);
                json!({"AccessKey": {
                    "UserName": key.user_name, "AccessKeyId": key.access_key_id, "Status": key.status,
                    "SecretAccessKey": key.secret_access_key, "CreateDate": key.create_date,
                }})
            }
            "ListAccessKeys" => {
                let name = required(input, "UserName")?;
                self.load(ctx, "user", name)?;
                let items: Vec<Value> = keys::for_user(&self.host, &account(ctx), name)
                    .into_iter()
                    .map(|k| json!({"UserName": k.user_name, "AccessKeyId": k.access_key_id, "Status": k.status, "CreateDate": k.create_date}))
                    .collect();
                json!({"AccessKeyMetadata": items, "IsTruncated": false})
            }
            "DeleteAccessKey" => {
                let id = required(input, "AccessKeyId")?;
                match keys::lookup(&self.host, id) {
                    Some(k) if k.account == account(ctx) => {
                        keys::delete(&self.host, id);
                    }
                    _ => {
                        return Err(no_such_entity(format!(
                            "The Access Key with id {id} cannot be found."
                        )))
                    }
                }
                json!({})
            }
            "PutRolePermissionsBoundary"
            | "PutUserPermissionsBoundary"
            | "DeleteRolePermissionsBoundary"
            | "DeleteUserPermissionsBoundary" => {
                let rec = self.load(ctx, kind, required(input, name_field)?)?;
                let mut body = rec.body.clone();
                if op.starts_with("Put") {
                    let arn = required(input, "PermissionsBoundary")?;
                    body["PermissionsBoundary"] = self.boundary(ctx, arn)?;
                } else if let Some(o) = body.as_object_mut() {
                    o.remove("PermissionsBoundary");
                }
                self.save(ctx, rec, body)?;
                json!({})
            }
            "UpdateAssumeRolePolicy" => {
                let doc = required(input, "PolicyDocument")?;
                if serde_json::from_str::<Value>(doc).is_err() {
                    return Err(CloudError::invalid("Syntax errors in policy.")
                        .with_code("MalformedPolicyDocument"));
                }
                let rec = self.load(ctx, "role", required(input, "RoleName")?)?;
                let mut body = rec.body.clone();
                body["AssumeRolePolicyDocument"] = json!(doc);
                self.save(ctx, rec, body)?;
                json!({})
            }
            "PassRole" => {
                self.pass_role(ctx, input)?;
                json!({})
            }
            _ => return self.more(ctx, op, input),
        })
    }

    /// IAM has already decided whether the caller may pass the role. CloudFormation needs a role
    /// that exists and trusts it; for other services a role that exists must trust them.
    fn pass_role(&self, ctx: &RequestContext, input: &OpInput) -> Result<(), CloudError> {
        let internal = input
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(mcle_sdk::DEPTH_HEADER));
        if !internal {
            return Err(
                CloudError::invalid("Could not find operation PassRole").with_code("InvalidAction")
            );
        }
        let arn = required(input, "RoleArn")?;
        let refused = || {
            CloudError::invalid(format!("Role {arn} is invalid or cannot be assumed"))
                .with_code("ValidationError")
        };
        let service = input
            .body_str("PassedToService")
            .unwrap_or("cloudformation.amazonaws.com");
        let strict = service == "cloudformation.amazonaws.com";
        let role = match self.load(ctx, "role", required(input, "RoleName")?) {
            Ok(role) => role,
            Err(_) if !strict => return Ok(()),
            Err(_) => return Err(refused()),
        };
        if role.body["Arn"] != arn {
            return Err(refused());
        }
        let trust: Value = role.body["AssumeRolePolicyDocument"]
            .as_str()
            .and_then(|d| serde_json::from_str(d).ok())
            .ok_or_else(refused)?;
        let many = |v: &Value| match v {
            Value::Array(a) => a.clone(),
            v => vec![v.clone()],
        };
        let trusted = many(&trust["Statement"]).iter().any(|s| {
            s["Effect"] == "Allow"
                && many(&s["Principal"]["Service"])
                    .iter()
                    .any(|p| p == service)
                && many(&s["Action"]).iter().any(|a| a == "sts:AssumeRole")
        });
        trusted.then_some(()).ok_or_else(refused)
    }

    /// The `PermissionsBoundary` element IAM returns for a boundary policy ARN.
    fn boundary(&self, ctx: &RequestContext, arn: &str) -> Result<Value, CloudError> {
        self.policy(ctx, arn).map_err(|_| {
            no_such_entity(format!(
                "Scope ARN: {arn} does not exist or is not attachable."
            ))
        })?;
        Ok(json!({"PermissionsBoundaryType": "Policy", "PermissionsBoundaryArn": arn}))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Iam {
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
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let managed = input
            .body_str("PolicyArn")
            .is_some_and(|a| a.contains(":iam::aws:policy/"));
        // The generic and the custom operations change the same records.
        let _records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        if meta.crud.is_some() && !(meta.name == "GetPolicy" && managed) {
            let mut input = input;
            if meta.name == "DeleteUser" {
                self.user_deletable(ctx, required(&input, "UserName")?)?;
            }
            if meta.name == "CreateOpenIDConnectProvider" {
                // Kept and returned without its scheme.
                let url = input
                    .body_str("Url")
                    .and_then(|u| u.strip_prefix("https://"));
                if let Some(url) = url.map(str::to_string) {
                    input.body["Url"] = json!(url.trim_end_matches('/'));
                }
            }
            if matches!(meta.name, "CreateRole" | "CreateUser") {
                if let Some(arn) = input.body_str("PermissionsBoundary").map(str::to_string) {
                    input.body["PermissionsBoundary"] = self.boundary(ctx, &arn)?;
                }
            }
            return self.generic.serve_now(ctx, meta, input);
        }
        let value = match meta.name {
            "GetPolicy" => self.get_managed_policy(ctx, required(&input, "PolicyArn")?)?,
            "ListPolicies" => self.list_policies(ctx, &input),
            _ => self.custom(ctx, meta.name, &input)?,
        };
        if meta.name == "GetAccountSummary" {
            let style = xml::Style {
                default_item: "entry",
                hint: &|_| None,
                rename: xml::same,
                wire: false,
            };
            return Ok(query::render_with(
                meta.name,
                NS,
                &ctx.request_id,
                &value,
                &style,
            ));
        }
        Ok(query::render(meta.name, NS, &ctx.request_id, &value))
    }
}
