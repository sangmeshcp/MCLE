#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::orgs::{self, FULL_ACCESS, SCP};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudTarget, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

/// One organization per sandbox, kept as a single document (see `mcle_cloud_aws::orgs`), whose
/// service control policies the AWS evaluator applies to member accounts.
pub struct Organizations {
    host: Host,
    crud: CrudEngine,
    /// Every operation loads the whole document, edits it and saves it back, so concurrent
    /// requests (Terraform creates policies and OUs in parallel) must not interleave.
    doc: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Organizations {
        host: host.clone(),
        crud: CrudEngine::new(host),
        doc: Mutex::new(()),
    })
}

const LOWER: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
const POLICY_TYPES: [&str; 6] = [
    SCP,
    "TAG_POLICY",
    "BACKUP_POLICY",
    "AISERVICES_OPT_OUT_POLICY",
    "CHATBOT_POLICY",
    "RESOURCE_CONTROL_POLICY",
];

fn err(code: &str, status: u16, msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code(code).with_status(status)
}

fn not_in_use() -> CloudError {
    err(
        "AWSOrganizationsNotInUseException",
        400,
        "Your account is not a member of an organization.",
    )
}

fn required<'a>(input: &'a OpInput, f: &str) -> Result<&'a str, CloudError> {
    input
        .body_str(f)
        .ok_or_else(|| err("InvalidInputException", 400, format!("{f} is required.")))
}

fn caller_account(ctx: &RequestContext) -> String {
    ctx.principal.account.clone().unwrap_or_default()
}

/// The kind of target an id names, from its prefix.
fn target_type(id: &str) -> &'static str {
    if id.starts_with("r-") {
        "ROOT"
    } else if id.starts_with("ou-") {
        "ORGANIZATIONAL_UNIT"
    } else {
        "ACCOUNT"
    }
}

impl Organizations {
    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp() as f64
    }

    fn id(&self, n: usize) -> String {
        self.host.ids.pick_alphabet(n, LOWER)
    }

    fn org(&self, sb: &SandboxId) -> Result<Value, CloudError> {
        orgs::load(&self.host, sb).ok_or_else(not_in_use)
    }

    fn save(&self, sb: &SandboxId, org: &Value) -> Result<(), CloudError> {
        orgs::save(&self.host, sb, org)
    }

    fn arn(org: &Value, kind: &str, id: &str) -> String {
        let master = org["org"]["MasterAccountId"].as_str().unwrap_or_default();
        let oid = org["org"]["Id"].as_str().unwrap_or_default();
        match kind {
            "account" => format!("arn:aws:organizations::{master}:account/{oid}/{id}"),
            "policy" => {
                format!("arn:aws:organizations::{master}:policy/{oid}/service_control_policy/{id}")
            }
            _ => format!("arn:aws:organizations::{master}:{kind}/{oid}/{id}"),
        }
    }

    /// Checks that `id` names the root, an OU or an account of `org`.
    fn target<'a>(org: &'a Value, id: &str) -> Result<&'a Value, CloudError> {
        let t = match target_type(id) {
            "ROOT" if org["root"]["Id"] == id => &org["root"],
            "ORGANIZATIONAL_UNIT" => &org["ous"][id],
            "ACCOUNT" => &org["accounts"][id],
            _ => &Value::Null,
        };
        if t.is_null() {
            return Err(err(
                "TargetNotFoundException",
                400,
                "You specified a target that doesn't exist.",
            ));
        }
        Ok(t)
    }

    fn policy<'a>(org: &'a Value, id: &str) -> Result<&'a Value, CloudError> {
        let p = &org["policies"][id];
        if p.is_null() {
            return Err(err(
                "PolicyNotFoundException",
                400,
                "We can't find a policy with the PolicyId that you specified.",
            ));
        }
        Ok(p)
    }

    fn attach(org: &mut Value, policy: &str, target: &str) {
        let list = org["attachments"]
            .as_object_mut()
            .map(|m| m.entry(target).or_insert_with(|| json!([])));
        if let Some(Value::Array(a)) = list {
            if !a.iter().any(|x| x == policy) {
                a.push(json!(policy));
            }
        }
    }

    /// New OUs and accounts start with FullAWSAccess while SCPs are enabled, as in AWS.
    fn attach_default(org: &mut Value, target: &str) {
        if orgs::scp_enabled(org) {
            Self::attach(org, FULL_ACCESS, target);
        }
    }

    fn parent_exists(org: &Value, id: &str) -> Result<(), CloudError> {
        if org["root"]["Id"] == id || !org["ous"][id].is_null() {
            return Ok(());
        }
        Err(err(
            "ParentNotFoundException",
            400,
            "We can't find a root or OU with the ParentId that you specified.",
        ))
    }

    fn children(org: &Value, parent: &str, kind: &str) -> Vec<Value> {
        org[kind]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, v)| v["Parent"] == parent)
            .map(|(_, v)| public(v))
            .collect()
    }

    /// The role AWS creates in each new account for the management account to assume.
    fn create_access_role(&self, sb: &SandboxId, account: &str, master: &str, name: &str) {
        let trust = json!({"Version": "2012-10-17", "Statement": [{"Effect": "Allow",
            "Principal": {"AWS": format!("arn:aws:iam::{master}:root")}, "Action": "sts:AssumeRole"}]});
        let body = json!({
            "RoleName": name,
            "RoleId": format!("AROA{}", self.host.ids.pick_alphabet(17, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567")),
            "Arn": format!("arn:aws:iam::{account}:role/{name}"),
            "Path": "/",
            "MaxSessionDuration": 3600,
            "AssumeRolePolicyDocument": trust.to_string(),
            "_attached": ["arn:aws:iam::aws:policy/AdministratorAccess"],
        });
        let t = CrudTarget {
            id: format!("{account}/{name}"),
            name: name.to_string(),
            parent: account.to_string(),
        };
        let _ = self.crud.create(sb, "role", &t, body);
    }

    fn custom(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        if op == "CreateOrganization" {
            if orgs::load(&self.host, sb).is_some() {
                return Err(err(
                    "AlreadyInOrganizationException",
                    409,
                    "The provided account is already a member of an organization.",
                ));
            }
            let master = caller_account(ctx);
            let feature_set = input.body_str("FeatureSet").unwrap_or("ALL");
            let oid = format!("o-{}", self.id(10));
            let rid = format!("r-{}", self.id(4));
            let mut org = json!({
                "org": {
                    "Id": oid,
                    "Arn": format!("arn:aws:organizations::{master}:organization/{oid}"),
                    "FeatureSet": feature_set,
                    "MasterAccountArn": format!("arn:aws:organizations::{master}:account/{oid}/{master}"),
                    "MasterAccountId": master,
                    "MasterAccountEmail": "management@example.com",
                    "AvailablePolicyTypes": [{"Type": SCP, "Status": "ENABLED"}],
                },
                "ous": {}, "accounts": {}, "policies": {}, "attachments": {}, "requests": {},
                "services": [],
            });
            org["root"] = json!({
                "Id": rid, "Arn": Self::arn(&org, "root", &rid), "Name": "Root", "PolicyTypes": [],
            });
            org["accounts"][&master] = json!({
                "Id": master, "Arn": Self::arn(&org, "account", &master),
                "Email": "management@example.com", "Name": "management", "Status": "ACTIVE",
                "State": "ACTIVE", "JoinedMethod": "INVITED", "JoinedTimestamp": self.now(),
                "Parent": rid,
            });
            org["policies"][FULL_ACCESS] = json!({
                "PolicySummary": {
                    "Id": FULL_ACCESS,
                    "Arn": "arn:aws:organizations::aws:policy/service_control_policy/p-FullAWSAccess",
                    "Name": "FullAWSAccess",
                    "Description": "Allows access to every operation",
                    "Type": SCP, "AwsManaged": true,
                },
                "Content": json!({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "*", "Resource": "*"}]}).to_string(),
            });
            self.save(sb, &org)?;
            return Ok(json!({"Organization": org["org"]}));
        }
        let mut org = self.org(sb)?;
        let out = match op {
            "DescribeOrganization" => json!({"Organization": org["org"]}),
            "DeleteOrganization" => {
                let others = org["accounts"].as_object().map_or(0, |a| a.len());
                if others > 1 {
                    return Err(err(
                        "OrganizationNotEmptyException",
                        400,
                        "To delete an organization you must first remove all member accounts (except the management account).",
                    ));
                }
                orgs::delete(&self.host, sb);
                return Ok(json!({}));
            }
            "ListRoots" => json!({"Roots": [org["root"]]}),
            "EnablePolicyType" | "DisablePolicyType" => {
                let root = required(input, "RootId")?;
                let ty = required(input, "PolicyType")?;
                if org["root"]["Id"] != root {
                    return Err(err(
                        "RootNotFoundException",
                        400,
                        "We can't find a root with the RootId that you specified.",
                    ));
                }
                if !POLICY_TYPES.contains(&ty) {
                    return Err(err("InvalidInputException", 400, "Invalid policy type."));
                }
                let enabled = org["root"]["PolicyTypes"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|t| t["Type"] == ty));
                let mut types: Vec<Value> = org["root"]["PolicyTypes"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if op == "EnablePolicyType" {
                    if enabled {
                        return Err(err(
                            "PolicyTypeAlreadyEnabledException",
                            400,
                            "The specified policy type is already enabled.",
                        ));
                    }
                    types.push(json!({"Type": ty, "Status": "ENABLED"}));
                    org["root"]["PolicyTypes"] = Value::Array(types);
                    if ty == SCP {
                        let mut targets = vec![root.to_string()];
                        for kind in ["ous", "accounts"] {
                            targets.extend(
                                org[kind]
                                    .as_object()
                                    .into_iter()
                                    .flatten()
                                    .map(|(k, _)| k.clone()),
                            );
                        }
                        for t in targets {
                            Self::attach(&mut org, FULL_ACCESS, &t);
                        }
                    }
                } else {
                    if !enabled {
                        return Err(err(
                            "PolicyTypeNotEnabledException",
                            400,
                            "This operation can be performed only for enabled policy types.",
                        ));
                    }
                    types.retain(|t| t["Type"] != ty);
                    org["root"]["PolicyTypes"] = Value::Array(types);
                    let ids: Vec<String> = org["policies"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .filter(|(_, p)| p["PolicySummary"]["Type"] == ty)
                        .map(|(k, _)| k.clone())
                        .collect();
                    if let Some(att) = org["attachments"].as_object_mut() {
                        for list in att.values_mut() {
                            if let Some(a) = list.as_array_mut() {
                                a.retain(|p| !ids.iter().any(|i| p == i));
                            }
                        }
                    }
                }
                self.save(sb, &org)?;
                json!({"Root": org["root"]})
            }
            "CreatePolicy" => {
                let ty = required(input, "Type")?;
                let content = required(input, "Content")?;
                if serde_json::from_str::<Value>(content).is_err() {
                    return Err(err(
                        "MalformedPolicyDocumentException",
                        400,
                        "The provided policy document doesn't meet the requirements of the specified policy type.",
                    ));
                }
                let name = required(input, "Name")?;
                let id = format!("p-{}", self.id(8));
                let summary = json!({
                    "Id": id, "Arn": Self::arn(&org, "policy", &id), "Name": name,
                    "Description": input.body_str("Description").unwrap_or_default(),
                    "Type": ty, "AwsManaged": false,
                });
                org["policies"][&id] = json!({"PolicySummary": summary, "Content": content});
                self.save(sb, &org)?;
                json!({"Policy": org["policies"][&id]})
            }
            "DescribePolicy" => {
                let id = required(input, "PolicyId")?;
                json!({"Policy": Self::policy(&org, id)?})
            }
            "UpdatePolicy" => {
                let id = required(input, "PolicyId")?.to_string();
                Self::policy(&org, &id)?;
                let p = &mut org["policies"][&id];
                if p["PolicySummary"]["AwsManaged"] == true {
                    return Err(err(
                        "PolicyChangesNotAllowedException",
                        400,
                        "Changes to the specified policy are not allowed.",
                    ));
                }
                for (field, at) in [("Name", "PolicySummary"), ("Description", "PolicySummary")] {
                    if let Some(v) = input.body_str(field) {
                        p[at][field] = json!(v);
                    }
                }
                if let Some(c) = input.body_str("Content") {
                    p["Content"] = json!(c);
                }
                let out = json!({"Policy": p});
                self.save(sb, &org)?;
                out
            }
            "DeletePolicy" => {
                let id = required(input, "PolicyId")?;
                Self::policy(&org, id)?;
                let in_use = org["attachments"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .any(|(_, l)| l.as_array().is_some_and(|a| a.iter().any(|p| p == id)));
                if in_use {
                    return Err(err(
                        "PolicyInUseException",
                        400,
                        "The policy is attached to one or more entities. You must detach it from all roots, OUs, and accounts before performing this operation.",
                    ));
                }
                if let Some(m) = org["policies"].as_object_mut() {
                    m.remove(id);
                }
                self.save(sb, &org)?;
                json!({})
            }
            "ListPolicies" => {
                let filter = input.body_str("Filter").unwrap_or(SCP);
                let items: Vec<Value> = org["policies"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(_, p)| p["PolicySummary"].clone())
                    .filter(|s| s["Type"] == filter)
                    .collect();
                json!({"Policies": items})
            }
            "AttachPolicy" | "DetachPolicy" => {
                let pid = required(input, "PolicyId")?;
                let target = required(input, "TargetId")?;
                let ty = Self::policy(&org, pid)?["PolicySummary"]["Type"].clone();
                Self::target(&org, target)?;
                let attached = org["attachments"][target]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|p| p == pid));
                if op == "AttachPolicy" {
                    let enabled = org["root"]["PolicyTypes"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|t| t["Type"] == ty));
                    if !enabled {
                        return Err(err(
                            "PolicyTypeNotEnabledException",
                            400,
                            "This operation can be performed only for enabled policy types.",
                        ));
                    }
                    if attached {
                        return Err(err(
                            "DuplicatePolicyAttachmentException",
                            400,
                            "The selected policy is already attached to the specified target.",
                        ));
                    }
                    Self::attach(&mut org, pid, target);
                } else {
                    if !attached {
                        return Err(err(
                            "PolicyNotAttachedException",
                            400,
                            "The policy isn't attached to the specified target in the specified root.",
                        ));
                    }
                    if let Some(a) = org["attachments"][target].as_array_mut() {
                        a.retain(|p| p != pid);
                    }
                }
                self.save(sb, &org)?;
                json!({})
            }
            "ListPoliciesForTarget" => {
                let target = required(input, "TargetId")?;
                Self::target(&org, target)?;
                let filter = input.body_str("Filter").unwrap_or(SCP);
                let items: Vec<Value> = org["attachments"][target]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|p| org["policies"][p]["PolicySummary"].clone())
                    .filter(|s| s["Type"] == filter)
                    .collect();
                json!({"Policies": items})
            }
            "ListTargetsForPolicy" => {
                let pid = required(input, "PolicyId")?;
                Self::policy(&org, pid)?;
                let items: Vec<Value> = org["attachments"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(_, l)| l.as_array().is_some_and(|a| a.iter().any(|p| p == pid)))
                    .filter_map(|(t, _)| {
                        let rec = Self::target(&org, t).ok()?;
                        Some(json!({"TargetId": t, "Arn": rec["Arn"], "Name": rec["Name"], "Type": target_type(t)}))
                    })
                    .collect();
                json!({"Targets": items})
            }
            "CreateOrganizationalUnit" => {
                let parent = required(input, "ParentId")?;
                Self::parent_exists(&org, parent)?;
                let name = required(input, "Name")?;
                let root = org["root"]["Id"].as_str().unwrap_or("r-0000").to_string();
                let id = format!("ou-{}-{}", &root[2..], self.id(8));
                org["ous"][&id] = json!({
                    "Id": id, "Arn": Self::arn(&org, "ou", &id), "Name": name, "Parent": parent,
                });
                Self::attach_default(&mut org, &id);
                self.save(sb, &org)?;
                json!({"OrganizationalUnit": public(&org["ous"][&id])})
            }
            "DescribeOrganizationalUnit"
            | "UpdateOrganizationalUnit"
            | "DeleteOrganizationalUnit" => {
                let id = required(input, "OrganizationalUnitId")?.to_string();
                if org["ous"][&id].is_null() {
                    return Err(err(
                        "OrganizationalUnitNotFoundException",
                        400,
                        "We can't find an OU with the OrganizationalUnitId that you specified.",
                    ));
                }
                match op {
                    "UpdateOrganizationalUnit" => {
                        if let Some(n) = input.body_str("Name") {
                            org["ous"][&id]["Name"] = json!(n);
                        }
                        self.save(sb, &org)?;
                    }
                    "DeleteOrganizationalUnit" => {
                        let busy = !Self::children(&org, &id, "ous").is_empty()
                            || !Self::children(&org, &id, "accounts").is_empty();
                        if busy {
                            return Err(err(
                                "OrganizationalUnitNotEmptyException",
                                400,
                                "The specified OU is not empty. Move all accounts to another root or OU, remove all OUs from the specified OU, and try the operation again.",
                            ));
                        }
                        for kind in ["ous", "attachments"] {
                            if let Some(m) = org[kind].as_object_mut() {
                                m.remove(&id);
                            }
                        }
                        self.save(sb, &org)?;
                        return Ok(json!({}));
                    }
                    _ => {}
                }
                json!({"OrganizationalUnit": public(&org["ous"][&id])})
            }
            "ListOrganizationalUnitsForParent" => {
                let parent = required(input, "ParentId")?;
                Self::parent_exists(&org, parent)?;
                json!({"OrganizationalUnits": Self::children(&org, parent, "ous")})
            }
            "ListAccountsForParent" => {
                let parent = required(input, "ParentId")?;
                Self::parent_exists(&org, parent)?;
                json!({"Accounts": Self::children(&org, parent, "accounts")})
            }
            "ListChildren" => {
                let parent = required(input, "ParentId")?;
                Self::parent_exists(&org, parent)?;
                let (kind, ty) = match required(input, "ChildType")? {
                    "ACCOUNT" => ("accounts", "ACCOUNT"),
                    _ => ("ous", "ORGANIZATIONAL_UNIT"),
                };
                let items: Vec<Value> = Self::children(&org, parent, kind)
                    .into_iter()
                    .map(|c| json!({"Id": c["Id"], "Type": ty}))
                    .collect();
                json!({"Children": items})
            }
            "ListParents" => {
                let child = required(input, "ChildId")?;
                Self::target(&org, child)?;
                let p = orgs::parent(&org, child).unwrap_or_default();
                json!({"Parents": [{"Id": p, "Type": target_type(&p)}]})
            }
            "CreateAccount" => {
                let email = required(input, "Email")?;
                let name = required(input, "AccountName")?;
                let id = self.host.ids.pick_alphabet(12, b"0123456789");
                let root = org["root"]["Id"].clone();
                let now = self.now();
                org["accounts"][&id] = json!({
                    "Id": id, "Arn": Self::arn(&org, "account", &id), "Email": email, "Name": name,
                    "Status": "ACTIVE", "State": "ACTIVE", "JoinedMethod": "CREATED",
                    "JoinedTimestamp": now, "Parent": root,
                });
                Self::attach_default(&mut org, &id);
                let rid = format!("car-{}", self.id(32));
                let status = json!({
                    "Id": rid, "AccountName": name, "State": "SUCCEEDED", "AccountId": id,
                    "RequestedTimestamp": now, "CompletedTimestamp": now,
                });
                org["requests"][&rid] = status.clone();
                let master = org["org"]["MasterAccountId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let role = input
                    .body_str("RoleName")
                    .unwrap_or("OrganizationAccountAccessRole");
                self.create_access_role(sb, &id, &master, role);
                self.save(sb, &org)?;
                json!({"CreateAccountStatus": status})
            }
            "DescribeCreateAccountStatus" => {
                let rid = required(input, "CreateAccountRequestId")?;
                let s = &org["requests"][rid];
                if s.is_null() {
                    return Err(err(
                        "CreateAccountStatusNotFoundException",
                        400,
                        "We can't find a create account request with the CreateAccountRequestId that you specified.",
                    ));
                }
                json!({"CreateAccountStatus": s})
            }
            "ListCreateAccountStatus" => {
                let items: Vec<Value> = org["requests"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(_, v)| v.clone())
                    .collect();
                json!({"CreateAccountStatuses": items})
            }
            "DescribeAccount" => {
                let id = required(input, "AccountId")?;
                let a = &org["accounts"][id];
                if a.is_null() {
                    return Err(err(
                        "AccountNotFoundException",
                        400,
                        "You specified an account that doesn't exist.",
                    ));
                }
                json!({"Account": public(a)})
            }
            "ListAccounts" => {
                let items: Vec<Value> = org["accounts"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(_, v)| public(v))
                    .collect();
                json!({"Accounts": items})
            }
            "MoveAccount" => {
                let id = required(input, "AccountId")?.to_string();
                let src = required(input, "SourceParentId")?;
                let dst = required(input, "DestinationParentId")?;
                if org["accounts"][&id].is_null() {
                    return Err(err(
                        "AccountNotFoundException",
                        400,
                        "You specified an account that doesn't exist.",
                    ));
                }
                Self::parent_exists(&org, src)?;
                Self::parent_exists(&org, dst)?;
                if org["accounts"][&id]["Parent"] != src {
                    return Err(err(
                        "SourceParentNotFoundException",
                        400,
                        "We can't find a source root or OU with the ParentId that you specified.",
                    ));
                }
                org["accounts"][&id]["Parent"] = json!(dst);
                self.save(sb, &org)?;
                json!({})
            }
            "RemoveAccountFromOrganization" | "CloseAccount" => {
                let id = required(input, "AccountId")?;
                if org["org"]["MasterAccountId"] == id {
                    return Err(err(
                        "ConstraintViolationException",
                        400,
                        "You can't remove the management account from an organization.",
                    ));
                }
                if org["delegated"][id]
                    .as_object()
                    .is_some_and(|d| !d.is_empty())
                {
                    return Err(err(
                        "ConstraintViolationException",
                        400,
                        "Deregister the delegated administrator before removing the account.",
                    ));
                }
                for kind in ["accounts", "attachments"] {
                    if let Some(m) = org[kind].as_object_mut() {
                        m.remove(id);
                    }
                }
                self.save(sb, &org)?;
                json!({})
            }
            "RegisterDelegatedAdministrator" | "DeregisterDelegatedAdministrator" => {
                let id = required(input, "AccountId")?;
                let service = required(input, "ServicePrincipal")?;
                if org["accounts"][id].is_null() {
                    return Err(err(
                        "AccountNotFoundException",
                        400,
                        "You specified an account that doesn't exist.",
                    ));
                }
                let registered = !org["delegated"][id][service].is_null();
                if op.starts_with("Register") {
                    if org["org"]["MasterAccountId"] == id {
                        return Err(err(
                            "ConstraintViolationException",
                            400,
                            "The management account can't be a delegated administrator.",
                        ));
                    }
                    if registered {
                        return Err(err(
                            "AccountAlreadyRegisteredException",
                            400,
                            "The account is already a delegated administrator for the service.",
                        ));
                    }
                    org["delegated"][id][service] = json!(self.now());
                } else {
                    if !registered {
                        return Err(err(
                            "AccountNotRegisteredException",
                            400,
                            "The account isn't a delegated administrator for the service.",
                        ));
                    }
                    if let Some(s) = org["delegated"][id].as_object_mut() {
                        s.remove(service);
                    }
                }
                self.save(sb, &org)?;
                json!({})
            }
            "ListDelegatedAdministrators" => {
                let service = input.body_str("ServicePrincipal");
                let items: Vec<Value> = org["delegated"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(id, services)| {
                        let since = match service {
                            Some(s) => services.get(s),
                            None => services.as_object().and_then(|o| o.values().next()),
                        }?;
                        let mut account = public(&org["accounts"][id]);
                        account["DelegationEnabledDate"] = since.clone();
                        Some(account)
                    })
                    .collect();
                delegation_page(input, "DelegatedAdministrators", items)?
            }
            "ListDelegatedServicesForAccount" => {
                let id = required(input, "AccountId")?;
                if org["accounts"][id].is_null() {
                    return Err(err(
                        "AccountNotFoundException",
                        400,
                        "You specified an account that doesn't exist.",
                    ));
                }
                let items: Vec<Value> = org["delegated"][id]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(
                        |(s, since)| json!({"ServicePrincipal": s, "DelegationEnabledDate": since}),
                    )
                    .collect();
                if items.is_empty() {
                    return Err(err(
                        "AccountNotRegisteredException",
                        400,
                        "The account isn't a delegated administrator.",
                    ));
                }
                delegation_page(input, "DelegatedServices", items)?
            }
            "ListAWSServiceAccessForOrganization" => {
                let items: Vec<Value> = org["services"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|s| json!({"ServicePrincipal": s, "DateEnabled": self.now()}))
                    .collect();
                json!({"EnabledServicePrincipals": items})
            }
            "EnableAWSServiceAccess" | "DisableAWSServiceAccess" => {
                let sp = required(input, "ServicePrincipal")?;
                let mut list: Vec<Value> = org["services"].as_array().cloned().unwrap_or_default();
                list.retain(|s| s != sp);
                if op.starts_with("Enable") {
                    list.push(json!(sp));
                }
                org["services"] = Value::Array(list);
                self.save(sb, &org)?;
                json!({})
            }
            "ListTagsForResource" => json!({"Tags": []}),
            "TagResource" | "UntagResource" => json!({}),
            _ => return Err(CloudError::not_implemented("organizations", op)),
        };
        Ok(out)
    }
}

fn delegation_page(input: &OpInput, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let number = |k: &str, or: usize| match &input.body[k] {
        Value::Null => Ok(or),
        v => v
            .as_u64()
            .map(|n| n as usize)
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            .ok_or_else(|| err("InvalidInputException", 400, "Invalid pagination value")),
    };
    let start = number("NextToken", 0)?;
    let size = number("MaxResults", 20)?.clamp(1, 20);
    let page: Vec<Value> = items.iter().skip(start).take(size).cloned().collect();
    let mut out = json!({ member: page });
    if start + size < items.len() {
        out["NextToken"] = json!((start + size).to_string());
    }
    Ok(out)
}

/// A record without MCLE's bookkeeping fields.
fn public(v: &Value) -> Value {
    let mut m: Map<String, Value> = v.as_object().cloned().unwrap_or_default();
    m.remove("Parent");
    Value::Object(m)
}

#[async_trait::async_trait]
impl ServiceFacade for Organizations {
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
        let _doc = self.doc.lock().unwrap_or_else(|e| e.into_inner());
        self.custom(ctx, meta.name, &input).map(OpOutput::json)
    }
}
