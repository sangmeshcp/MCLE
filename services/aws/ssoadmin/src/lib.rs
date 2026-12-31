#![forbid(unsafe_code)]
//! The control plane of IAM Identity Center. Every account has one instance, whose identity
//! store is the one `identitystore` serves. Assignments and provisioning are applied when the
//! request is made and report `IN_PROGRESS` once, as the cloud's asynchronous calls do.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

const PAGE: usize = 100;
/// Managed and customer managed policies per permission set.
const MAX_POLICIES: usize = 20;
const MAX_TAGS: usize = 50;

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("ResourceNotFoundException")
}

fn conflict(message: impl Into<String>) -> CloudError {
    CloudError::conflict(message)
        .with_code("ConflictException")
        .with_status(409)
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn account(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Aws { account, .. } => account.clone(),
        _ => "000000000000".into(),
    }
}

fn digest(s: &str, len: usize) -> String {
    let hex: String = Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    hex.get(..len).unwrap_or(&hex).to_string()
}

fn instance_id(account: &str) -> String {
    format!("ssoins-{}", digest(&format!("sso/{account}"), 16))
}

fn instance_arn(account: &str) -> String {
    format!("arn:aws:sso:::instance/{}", instance_id(account))
}

/// Matches the store `identitystore` derives for the account.
fn store_id(account: &str) -> String {
    format!("d-{}", digest(account, 10))
}

/// `PT1H` to `PT12H`, the session durations a permission set allows.
fn session_duration(s: &str) -> Result<(), CloudError> {
    let body = s.strip_prefix("PT").unwrap_or_default();
    let mut seconds = 0u64;
    let mut number = String::new();
    for c in body.chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let unit = match c {
            'H' => 3600,
            'M' => 60,
            'S' => 1,
            _ => 0,
        };
        let n: u64 = number.parse().unwrap_or(0);
        if unit == 0 || number.is_empty() {
            seconds = 0;
            break;
        }
        seconds = seconds.saturating_add(n.saturating_mul(unit));
        number.clear();
    }
    if number.is_empty() && (3600..=43_200).contains(&seconds) {
        Ok(())
    } else {
        Err(invalid("SessionDuration must be between PT1H and PT12H."))
    }
}

fn tags_of(list: &Value, into: &mut BTreeMap<String, String>) -> Result<(), CloudError> {
    for t in list.as_array().into_iter().flatten() {
        let key = text(t, "Key");
        if key.is_empty() || key.len() > 128 || key.starts_with("aws:") {
            return Err(invalid(
                "A tag key is 1 to 128 characters and not aws: prefixed.",
            ));
        }
        into.insert(key.into(), text(t, "Value").into());
    }
    if into.len() > MAX_TAGS {
        return Err(invalid(format!("A resource can have {MAX_TAGS} tags.")));
    }
    Ok(())
}

fn page(body: &Value, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let start = match body["NextToken"].as_str() {
        None | Some("") => 0,
        Some(t) => t
            .parse::<usize>()
            .map_err(|_| invalid("NextToken is not valid."))?,
    };
    let size = body["MaxResults"]
        .as_u64()
        .map_or(PAGE, |n| (n as usize).clamp(1, PAGE));
    let end = items.len().min(start.saturating_add(size));
    let mut out = json!({ member: items.get(start..end).unwrap_or_default() });
    if end < items.len() {
        out["NextToken"] = json!(end.to_string());
    }
    Ok(out)
}

/// A permission set as stored; `version` rises when what an account would receive changes.
fn new_version(set: &mut Value) {
    set["version"] = json!(set["version"].as_u64().unwrap_or(0) + 1);
}

struct Sso {
    host: Host,
    sets: Store<Value>,
    assignments: Store<Value>,
    /// `(account, permission set)` to the version the account holds.
    provisioned: Store<Value>,
    requests: Store<Value>,
    instances: Store<Value>,
    users: Store<Value>,
    groups: Store<Value>,
    changes: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let store = |ns: &'static str| Store::new(host.state.clone(), ns);
    Arc::new(Sso {
        host: host.clone(),
        sets: store("ssoadmin-permission-sets"),
        assignments: store("ssoadmin-assignments"),
        provisioned: store("ssoadmin-provisioned"),
        requests: store("ssoadmin-requests"),
        instances: store("ssoadmin-instances"),
        // Written by `identitystore`, read to check that a principal exists.
        users: store("identitystore-users"),
        groups: store("identitystore-groups"),
        changes: Mutex::new(()),
    })
}

impl Sso {
    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp_nanos() as f64 / 1e9
    }

    fn key(ctx: &RequestContext, rest: &str) -> String {
        format!("{}/{rest}", account(ctx))
    }

    fn list(&self, ctx: &RequestContext, store: &Store<Value>, prefix: &str) -> Vec<Value> {
        store
            .list(&ctx.sandbox, &Self::key(ctx, prefix))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    fn instance(&self, ctx: &RequestContext) -> Value {
        let a = account(ctx);
        let stored = self.instances.get(&ctx.sandbox, &a).unwrap_or_default();
        let mut v = json!({
            "InstanceArn": instance_arn(&a), "IdentityStoreId": store_id(&a),
            "OwnerAccountId": a, "CreatedDate": 1_704_067_200, "Status": "ACTIVE",
        });
        if let Some(n) = stored["Name"].as_str() {
            v["Name"] = json!(n);
        }
        v
    }

    fn check_instance(&self, ctx: &RequestContext, body: &Value) -> Result<(), CloudError> {
        let arn = text(body, "InstanceArn");
        if arn == instance_arn(&account(ctx)) {
            Ok(())
        } else {
            Err(missing(format!("Instance {arn} was not found.")))
        }
    }

    fn set(&self, ctx: &RequestContext, arn: &str) -> Result<(String, Value), CloudError> {
        let prefix = format!(
            "arn:aws:sso:::permissionSet/{}/",
            instance_id(&account(ctx))
        );
        arn.strip_prefix(&prefix)
            .and_then(|id| {
                let key = Self::key(ctx, id);
                Some((key.clone(), self.sets.get(&ctx.sandbox, &key)?))
            })
            .ok_or_else(|| missing(format!("PermissionSet {arn} was not found.")))
    }

    fn set_out(set: &Value) -> Value {
        let mut out = Map::new();
        for k in [
            "Name",
            "PermissionSetArn",
            "Description",
            "CreatedDate",
            "SessionDuration",
            "RelayState",
        ] {
            if let Some(v) = set.get(k).filter(|v| !v.is_null()) {
                out.insert(k.into(), v.clone());
            }
        }
        Value::Object(out)
    }

    fn create_set(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = text(body, "Name");
        let ok = (1..=32).contains(&name.len())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_+=,.@-".contains(c));
        if !ok {
            return Err(invalid("Name must be 1 to 32 letters, digits or _+=,.@-"));
        }
        if self
            .list(ctx, &self.sets, "")
            .iter()
            .any(|s| s["Name"] == name)
        {
            return Err(conflict(format!("PermissionSet {name} already exists.")));
        }
        let duration = body["SessionDuration"].as_str().unwrap_or("PT1H");
        session_duration(duration)?;
        let mut tags = BTreeMap::new();
        tags_of(&body["Tags"], &mut tags)?;
        let id = format!("ps-{}", self.host.ids.hex(16));
        let arn = format!(
            "arn:aws:sso:::permissionSet/{}/{id}",
            instance_id(&account(ctx))
        );
        let mut set = json!({
            "Name": name, "PermissionSetArn": arn, "SessionDuration": duration,
            "CreatedDate": self.now(), "version": 1, "managed": [], "customer": [], "tags": tags,
        });
        for k in ["Description", "RelayState"] {
            if let Some(v) = body[k].as_str() {
                set[k] = json!(v);
            }
        }
        self.sets.put(&ctx.sandbox, &Self::key(ctx, &id), &set)?;
        Ok(json!({ "PermissionSet": Self::set_out(&set) }))
    }

    /// Changes a permission set's record.
    fn change(
        &self,
        ctx: &RequestContext,
        body: &Value,
        f: impl FnOnce(&mut Value) -> Result<(), CloudError>,
    ) -> Result<Value, CloudError> {
        let (key, mut set) = self.set(ctx, text(body, "PermissionSetArn"))?;
        f(&mut set)?;
        new_version(&mut set);
        self.sets.put(&ctx.sandbox, &key, &set)?;
        Ok(json!({}))
    }

    fn policy_count(set: &Value) -> usize {
        ["managed", "customer"]
            .iter()
            .map(|k| set[k].as_array().map_or(0, Vec::len))
            .sum()
    }

    fn attach(set: &mut Value, list: &str, item: Value) -> Result<(), CloudError> {
        if set[list].as_array().is_some_and(|l| l.contains(&item)) {
            return Err(conflict("The policy is already attached."));
        }
        if Self::policy_count(set) >= MAX_POLICIES {
            return Err(CloudError::invalid("Too many policies.")
                .with_code("ServiceQuotaExceededException"));
        }
        if let Some(l) = set[list].as_array_mut() {
            l.push(item);
        }
        Ok(())
    }

    fn detach(
        set: &mut Value,
        list: &str,
        keep: impl Fn(&Value) -> bool,
    ) -> Result<(), CloudError> {
        let Some(l) = set[list].as_array_mut() else {
            return Err(missing("The policy is not attached."));
        };
        let before = l.len();
        l.retain(keep);
        if l.len() == before {
            return Err(missing("The policy is not attached."));
        }
        Ok(())
    }

    fn reference(v: &Value) -> Result<Value, CloudError> {
        let name = text(v, "Name");
        if name.is_empty() {
            return Err(invalid("A customer managed policy reference needs a Name."));
        }
        let path = v["Path"].as_str().unwrap_or("/");
        Ok(json!({"Name": name, "Path": path}))
    }

    fn assignments_of(&self, ctx: &RequestContext) -> Vec<Value> {
        self.list(ctx, &self.assignments, "")
    }

    fn provision(&self, ctx: &RequestContext, target: &str, set: &Value) -> Result<(), CloudError> {
        let id = text(set, "PermissionSetArn")
            .rsplit('/')
            .next()
            .unwrap_or_default();
        self.provisioned.put(
            &ctx.sandbox,
            &Self::key(ctx, &format!("{target}/{id}")),
            &json!({"AccountId": target, "PermissionSetArn": set["PermissionSetArn"],
                    "version": set["version"]}),
        )?;
        Ok(())
    }

    fn record_request(
        &self,
        ctx: &RequestContext,
        kind: &str,
        mut status: Value,
    ) -> Result<Value, CloudError> {
        let id = self.host.ids.uuid().to_string();
        status["RequestId"] = json!(id);
        status["CreatedDate"] = json!(self.now());
        self.requests.put(
            &ctx.sandbox,
            &Self::key(ctx, &format!("{kind}/{id}")),
            &status,
        )?;
        let mut pending = status;
        if let Some(o) = pending.as_object_mut() {
            o.remove("FailureReason");
            o.insert("Status".into(), json!("IN_PROGRESS"));
        }
        Ok(pending)
    }

    fn request(&self, ctx: &RequestContext, kind: &str, id: &str) -> Result<Value, CloudError> {
        self.requests
            .get(&ctx.sandbox, &Self::key(ctx, &format!("{kind}/{id}")))
            .ok_or_else(|| missing(format!("Request {id} was not found.")))
    }

    fn requests_of(&self, ctx: &RequestContext, kind: &str, body: &Value) -> Vec<Value> {
        let want = body["Filter"]["Status"].as_str();
        self.list(ctx, &self.requests, &format!("{kind}/"))
            .into_iter()
            .filter(|r| want.is_none_or(|w| r["Status"] == w))
            .map(|r| {
                json!({"Status": r["Status"], "RequestId": r["RequestId"],
                       "CreatedDate": r["CreatedDate"]})
            })
            .collect()
    }

    fn assignment(
        &self,
        ctx: &RequestContext,
        body: &Value,
        create: bool,
    ) -> Result<Value, CloudError> {
        let (_, set) = self.set(ctx, text(body, "PermissionSetArn"))?;
        let target = text(body, "TargetId");
        if text(body, "TargetType") != "AWS_ACCOUNT"
            || target.len() != 12
            || !target.bytes().all(|c| c.is_ascii_digit())
        {
            return Err(invalid(
                "TargetId must be an account id, TargetType AWS_ACCOUNT.",
            ));
        }
        let kind = text(body, "PrincipalType");
        let principals = match kind {
            "USER" => &self.users,
            "GROUP" => &self.groups,
            _ => return Err(invalid("PrincipalType must be USER or GROUP.")),
        };
        let principal = text(body, "PrincipalId");
        if principal.is_empty() {
            return Err(invalid("PrincipalId is required."));
        }
        let arn = text(&set, "PermissionSetArn");
        let id = arn.rsplit('/').next().unwrap_or_default();
        let key = Self::key(ctx, &format!("{target}/{id}/{kind}/{principal}"));
        let mut status = json!({
            "Status": "SUCCEEDED", "TargetId": target, "TargetType": "AWS_ACCOUNT",
            "PermissionSetArn": arn, "PrincipalType": kind, "PrincipalId": principal,
        });
        if create {
            if principals
                .get(&ctx.sandbox, &Self::key(ctx, principal))
                .is_some()
            {
                self.assignments.put(
                    &ctx.sandbox,
                    &key,
                    &json!({"AccountId": target, "PermissionSetArn": arn,
                            "PrincipalType": kind, "PrincipalId": principal}),
                )?;
                self.provision(ctx, target, &set)?;
            } else {
                status["Status"] = json!("FAILED");
                status["FailureReason"] = json!(format!(
                    "The {kind} {principal} was not found in the identity store."
                ));
            }
        } else {
            self.assignments.delete(&ctx.sandbox, &key);
            if !self
                .assignments_of(ctx)
                .iter()
                .any(|a| a["AccountId"] == target && a["PermissionSetArn"] == arn)
            {
                self.provisioned
                    .delete(&ctx.sandbox, &Self::key(ctx, &format!("{target}/{id}")));
            }
        }
        let (request, member) = if create {
            ("create", "AccountAssignmentCreationStatus")
        } else {
            ("delete", "AccountAssignmentDeletionStatus")
        };
        let pending = self.record_request(ctx, request, status)?;
        Ok(json!({ member: pending }))
    }

    fn provision_set(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let (_, set) = self.set(ctx, text(body, "PermissionSetArn"))?;
        let arn = text(&set, "PermissionSetArn");
        let target = body["TargetId"].as_str();
        let targets: BTreeSet<String> = match text(body, "TargetType") {
            "AWS_ACCOUNT" => [target
                .ok_or_else(|| invalid("TargetId is required for AWS_ACCOUNT."))?
                .to_string()]
            .into(),
            "ALL_PROVISIONED_ACCOUNTS" => self
                .list(ctx, &self.provisioned, "")
                .iter()
                .filter(|p| p["PermissionSetArn"] == arn)
                .map(|p| text(p, "AccountId").to_string())
                .collect(),
            _ => return Err(invalid("TargetType is not valid.")),
        };
        for t in &targets {
            self.provision(ctx, t, &set)?;
        }
        let mut status = json!({"Status": "SUCCEEDED", "PermissionSetArn": arn});
        if let Some(t) = target {
            status["AccountId"] = json!(t);
        }
        let pending = self.record_request(ctx, "provision", status)?;
        Ok(json!({ "PermissionSetProvisioningStatus": pending }))
    }

    /// Whether `provisioned` holds the current version of its permission set.
    fn matches_filter(&self, ctx: &RequestContext, p: &Value, body: &Value) -> bool {
        let Some(want) = body["ProvisioningStatus"].as_str() else {
            return true;
        };
        let latest = self
            .set(ctx, text(p, "PermissionSetArn"))
            .is_ok_and(|(_, s)| s["version"] == p["version"]);
        (want == "LATEST_PERMISSION_SET_PROVISIONED") == latest
    }

    fn set_tags(
        &self,
        ctx: &RequestContext,
        body: &Value,
        f: impl FnOnce(&mut BTreeMap<String, String>) -> Result<(), CloudError>,
    ) -> Result<BTreeMap<String, String>, CloudError> {
        let (key, mut set) = self.set(ctx, text(body, "ResourceArn"))?;
        let mut tags: BTreeMap<String, String> = set["tags"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
            .collect();
        f(&mut tags)?;
        set["tags"] = json!(tags);
        self.sets.put(&ctx.sandbox, &key, &set)?;
        Ok(tags)
    }

    fn serve(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.changes.lock().unwrap_or_else(|e| e.into_inner());
        let tagging = matches!(op, "TagResource" | "UntagResource" | "ListTagsForResource");
        if op != "ListInstances" && !(tagging && body["InstanceArn"].is_null()) {
            self.check_instance(ctx, body)?;
        }
        match op {
            "ListInstances" => page(body, "Instances", vec![self.instance(ctx)]),
            "DescribeInstance" => {
                let mut v = self.instance(ctx);
                let a = account(ctx);
                v["IdentityStoreArn"] = json!(format!(
                    "arn:aws:identitystore::{a}:identitystore/{}",
                    store_id(&a)
                ));
                Ok(v)
            }
            "UpdateInstance" => {
                let name = body["Name"]
                    .as_str()
                    .filter(|n| !n.is_empty())
                    .ok_or_else(|| invalid("MCLE only changes an instance's Name."))?;
                self.instances
                    .put(&ctx.sandbox, &account(ctx), &json!({ "Name": name }))?;
                Ok(json!({}))
            }
            "CreatePermissionSet" => self.create_set(ctx, body),
            "DescribePermissionSet" => {
                let (_, set) = self.set(ctx, text(body, "PermissionSetArn"))?;
                Ok(json!({ "PermissionSet": Self::set_out(&set) }))
            }
            "UpdatePermissionSet" => self.change(ctx, body, |set| {
                if let Some(d) = body["SessionDuration"].as_str() {
                    session_duration(d)?;
                }
                for k in ["Description", "SessionDuration", "RelayState"] {
                    if let Some(v) = body[k].as_str() {
                        set[k] = json!(v);
                    }
                }
                Ok(())
            }),
            "DeletePermissionSet" => {
                let (key, set) = self.set(ctx, text(body, "PermissionSetArn"))?;
                let arn = &set["PermissionSetArn"];
                if self
                    .assignments_of(ctx)
                    .iter()
                    .any(|a| &a["PermissionSetArn"] == arn)
                {
                    return Err(conflict(
                        "The permission set still has account assignments.",
                    ));
                }
                for p in self.list(ctx, &self.provisioned, "") {
                    if &p["PermissionSetArn"] == arn {
                        let id = text(&set, "PermissionSetArn")
                            .rsplit('/')
                            .next()
                            .unwrap_or_default();
                        self.provisioned.delete(
                            &ctx.sandbox,
                            &Self::key(ctx, &format!("{}/{id}", text(&p, "AccountId"))),
                        );
                    }
                }
                self.sets.delete(&ctx.sandbox, &key);
                Ok(json!({}))
            }
            "ListPermissionSets" => {
                let mut sets = self.list(ctx, &self.sets, "");
                sets.sort_by_key(|s| text(s, "Name").to_string());
                let arns = sets.iter().map(|s| s["PermissionSetArn"].clone()).collect();
                page(body, "PermissionSets", arns)
            }
            "AttachManagedPolicyToPermissionSet" => {
                let arn = text(body, "ManagedPolicyArn");
                if !arn.starts_with("arn:aws:iam::aws:policy/") {
                    return Err(invalid("ManagedPolicyArn must be an AWS managed policy."));
                }
                let name = arn.rsplit('/').next().unwrap_or_default();
                self.change(ctx, body, |set| {
                    Self::attach(set, "managed", json!({"Arn": arn, "Name": name}))
                })
            }
            "DetachManagedPolicyFromPermissionSet" => {
                let arn = text(body, "ManagedPolicyArn");
                self.change(ctx, body, |set| {
                    Self::detach(set, "managed", |p| p["Arn"] != arn)
                })
            }
            "ListManagedPoliciesInPermissionSet" => {
                let (_, set) = self.set(ctx, text(body, "PermissionSetArn"))?;
                let list = set["managed"].as_array().cloned().unwrap_or_default();
                page(body, "AttachedManagedPolicies", list)
            }
            "AttachCustomerManagedPolicyReferenceToPermissionSet" => {
                let r = Self::reference(&body["CustomerManagedPolicyReference"])?;
                self.change(ctx, body, |set| Self::attach(set, "customer", r))
            }
            "DetachCustomerManagedPolicyReferenceFromPermissionSet" => {
                let r = Self::reference(&body["CustomerManagedPolicyReference"])?;
                self.change(ctx, body, |set| Self::detach(set, "customer", |p| *p != r))
            }
            "ListCustomerManagedPolicyReferencesInPermissionSet" => {
                let (_, set) = self.set(ctx, text(body, "PermissionSetArn"))?;
                let list = set["customer"].as_array().cloned().unwrap_or_default();
                page(body, "CustomerManagedPolicyReferences", list)
            }
            "PutInlinePolicyToPermissionSet" => {
                let policy = text(body, "InlinePolicy");
                if !serde_json::from_str::<Value>(policy).is_ok_and(|p| !p["Statement"].is_null()) {
                    return Err(invalid("InlinePolicy must be a policy document."));
                }
                self.change(ctx, body, |set| {
                    set["inline"] = json!(policy);
                    Ok(())
                })
            }
            "GetInlinePolicyForPermissionSet" => {
                let (_, set) = self.set(ctx, text(body, "PermissionSetArn"))?;
                Ok(json!({ "InlinePolicy": text(&set, "inline") }))
            }
            "DeleteInlinePolicyFromPermissionSet" => self.change(ctx, body, |set| {
                set["inline"] = Value::Null;
                Ok(())
            }),
            "PutPermissionsBoundaryToPermissionSet" => {
                let b = &body["PermissionsBoundary"];
                let boundary = match (
                    b["ManagedPolicyArn"].as_str(),
                    b.get("CustomerManagedPolicyReference"),
                ) {
                    (Some(arn), None) => json!({ "ManagedPolicyArn": arn }),
                    (None, Some(r)) => {
                        json!({ "CustomerManagedPolicyReference": Self::reference(r)? })
                    }
                    _ => return Err(invalid("A boundary is one managed policy.")),
                };
                self.change(ctx, body, |set| {
                    set["boundary"] = boundary;
                    Ok(())
                })
            }
            "GetPermissionsBoundaryForPermissionSet" => {
                let (_, set) = self.set(ctx, text(body, "PermissionSetArn"))?;
                if set["boundary"].is_null() {
                    return Err(missing("The permission set has no permissions boundary."));
                }
                Ok(json!({ "PermissionsBoundary": set["boundary"] }))
            }
            "DeletePermissionsBoundaryFromPermissionSet" => self.change(ctx, body, |set| {
                set["boundary"] = Value::Null;
                Ok(())
            }),
            "CreateAccountAssignment" => self.assignment(ctx, body, true),
            "DeleteAccountAssignment" => self.assignment(ctx, body, false),
            "DescribeAccountAssignmentCreationStatus" => {
                let id = text(body, "AccountAssignmentCreationRequestId");
                Ok(json!({ "AccountAssignmentCreationStatus": self.request(ctx, "create", id)? }))
            }
            "DescribeAccountAssignmentDeletionStatus" => {
                let id = text(body, "AccountAssignmentDeletionRequestId");
                Ok(json!({ "AccountAssignmentDeletionStatus": self.request(ctx, "delete", id)? }))
            }
            "ListAccountAssignmentCreationStatus" => page(
                body,
                "AccountAssignmentsCreationStatus",
                self.requests_of(ctx, "create", body),
            ),
            "ListAccountAssignmentDeletionStatus" => page(
                body,
                "AccountAssignmentsDeletionStatus",
                self.requests_of(ctx, "delete", body),
            ),
            "ListAccountAssignments" => {
                let (account, arn) = (text(body, "AccountId"), text(body, "PermissionSetArn"));
                self.set(ctx, arn)?;
                let mut all = self.assignments_of(ctx);
                all.retain(|a| a["AccountId"] == account && a["PermissionSetArn"] == arn);
                page(body, "AccountAssignments", all)
            }
            "ListAccountAssignmentsForPrincipal" => {
                let (id, kind) = (text(body, "PrincipalId"), text(body, "PrincipalType"));
                let only = body["Filter"]["AccountId"].as_str();
                let mut all = self.assignments_of(ctx);
                all.retain(|a| {
                    a["PrincipalId"] == id
                        && a["PrincipalType"] == kind
                        && only.is_none_or(|o| a["AccountId"] == o)
                });
                page(body, "AccountAssignments", all)
            }
            "ProvisionPermissionSet" => self.provision_set(ctx, body),
            "DescribePermissionSetProvisioningStatus" => {
                let id = text(body, "ProvisionPermissionSetRequestId");
                Ok(
                    json!({ "PermissionSetProvisioningStatus": self.request(ctx, "provision", id)? }),
                )
            }
            "ListPermissionSetProvisioningStatus" => page(
                body,
                "PermissionSetsProvisioningStatus",
                self.requests_of(ctx, "provision", body),
            ),
            "ListAccountsForProvisionedPermissionSet" => {
                let (_, set) = self.set(ctx, text(body, "PermissionSetArn"))?;
                let mut all = self.list(ctx, &self.provisioned, "");
                all.retain(|p| {
                    p["PermissionSetArn"] == set["PermissionSetArn"]
                        && self.matches_filter(ctx, p, body)
                });
                let ids = all.iter().map(|p| p["AccountId"].clone()).collect();
                page(body, "AccountIds", ids)
            }
            "ListPermissionSetsProvisionedToAccount" => {
                let mut all = self.list(
                    ctx,
                    &self.provisioned,
                    &format!("{}/", text(body, "AccountId")),
                );
                all.retain(|p| self.matches_filter(ctx, p, body));
                let arns = all.iter().map(|p| p["PermissionSetArn"].clone()).collect();
                page(body, "PermissionSets", arns)
            }
            "TagResource" => {
                self.set_tags(ctx, body, |t| tags_of(&body["Tags"], t))?;
                Ok(json!({}))
            }
            "UntagResource" => {
                self.set_tags(ctx, body, |t| {
                    for k in body["TagKeys"].as_array().into_iter().flatten() {
                        t.remove(k.as_str().unwrap_or_default());
                    }
                    Ok(())
                })?;
                Ok(json!({}))
            }
            "ListTagsForResource" => {
                let tags = self.set_tags(ctx, body, |_| Ok(()))?;
                let list = tags
                    .iter()
                    .map(|(k, v)| json!({"Key": k, "Value": v}))
                    .collect();
                page(body, "Tags", list)
            }
            name => Err(CloudError::not_implemented("sso", name)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Sso {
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
        Ok(OpOutput::json(self.serve(ctx, meta.name, &input.body)?))
    }
}
