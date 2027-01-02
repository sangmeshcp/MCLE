//! Password changes, service-specific credentials, the credential report and the account's
//! authorization details.

use crate::more::{array, conflict, page, stamp};
use crate::{account, no_such_entity, required, url_encode, Iam};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use mcle_cloud_aws::keys;
use mcle_engine_directory::PasswordHash;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, CrudRecord, OpInput, RequestContext, Store};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const SERVICES: [&str; 4] = [
    "codecommit.amazonaws.com",
    "cassandra.amazonaws.com",
    "bedrock.amazonaws.com",
    "logs.amazonaws.com",
];
const PER_SERVICE: usize = 2;
const REPORT_LIFETIME: i64 = 4 * 3600;

/// What is kept of a console password, which `ChangePassword` checks the old one against.
pub fn hashed(password: &str) -> Result<Value, CloudError> {
    PasswordHash::new(password)
        .map(|h| json!(h))
        .map_err(|_| CloudError::new(ErrorKind::Internal, "no randomness for a password hash"))
}

fn matches(kept: &Value, password: &str) -> bool {
    serde_json::from_value::<PasswordHash>(kept.clone()).is_ok_and(|h| h.verify(password))
}

/// The password rules of the account, applied to a new password.
fn allowed(policy: Option<&Value>, password: &str) -> Result<(), CloudError> {
    let minimum = policy
        .and_then(|p| p["MinimumPasswordLength"].as_str())
        .and_then(|n| n.parse().ok())
        .unwrap_or(1);
    let requires = |k: &str| policy.is_some_and(|p| p[k] == true);
    let has = |f: fn(char) -> bool| password.chars().any(f);
    let ok = password.chars().count() >= minimum
        && (!requires("RequireNumbers") || has(|c| c.is_ascii_digit()))
        && (!requires("RequireUppercaseCharacters") || has(|c| c.is_ascii_uppercase()))
        && (!requires("RequireLowercaseCharacters") || has(|c| c.is_ascii_lowercase()))
        && (!requires("RequireSymbols") || has(|c| "!@#$%^&*()_+-=[]{}|'".contains(c)));
    if ok {
        Ok(())
    } else {
        Err(
            CloudError::invalid("The password does not meet the account password policy.")
                .with_code("PasswordPolicyViolation"),
        )
    }
}

/// A credential without the member that only its creation and reset show.
fn metadata(c: &Value) -> Value {
    let mut c = c.clone();
    if let Some(o) = c.as_object_mut() {
        o.remove("ServicePassword");
    }
    c
}

/// A policy document as the account details carry it.
fn document(v: &Value) -> Value {
    match v.as_str() {
        Some(s) => json!(url_encode(s)),
        None => json!(url_encode(&v.to_string())),
    }
}

fn inline(r: &CrudRecord) -> Vec<Value> {
    r.body["_inline"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, doc)| json!({"PolicyName": name, "PolicyDocument": document(doc)}))
        .collect()
}

fn attached(r: &CrudRecord) -> Vec<Value> {
    array(&r.body["_attached"])
        .iter()
        .filter_map(Value::as_str)
        .map(|a| json!({"PolicyName": a.rsplit('/').next().unwrap_or_default(), "PolicyArn": a}))
        .collect()
}

/// The members of a user, group or role that every detail entry starts from.
fn detail(r: &CrudRecord, lists: &str) -> Value {
    let mut out = crate::more::view(r);
    out[lists] = json!(inline(r));
    out["AttachedManagedPolicies"] = json!(attached(r));
    out
}

impl Iam {
    pub(crate) fn remainder(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        match op {
            "ChangePassword" => self.change_password(ctx, input),
            "GenerateCredentialReport" | "GetCredentialReport" => self.credential_report(ctx, op),
            "GetAccountAuthorizationDetails" => Ok(self.authorization_details(ctx, input)),
            _ => self.service_credentials(ctx, op, input),
        }
    }

    fn change_password(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let user = self.user_of(ctx, input)?;
        let (old, new) = (
            required(input, "OldPassword")?,
            required(input, "NewPassword")?,
        );
        if user.body["_login"].is_null() {
            return Err(no_such_entity(format!(
                "Login Profile for User {} cannot be found.",
                user.name
            )));
        }
        let mut body = user.body.clone();
        if !matches(&body["_password"], old) {
            return Err(CloudError::new(
                ErrorKind::AccessDenied,
                "The old password was incorrect.",
            )
            .with_code("AccessDenied"));
        }
        allowed(self.setting(ctx, "password-policy").as_ref(), new)?;
        body["_password"] = hashed(new)?;
        body["_login"]["PasswordResetRequired"] = json!(false);
        self.save(ctx, user, body)?;
        Ok(json!({}))
    }

    fn service_credentials(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let user = self.user_of(ctx, input)?;
        let mut body = user.body.clone();
        let mut held = array(&body["_service"]);
        if op == "ListServiceSpecificCredentials" {
            let service = input.body_str("ServiceName");
            let shown: Vec<Value> = held
                .iter()
                .filter(|c| service.is_none_or(|s| c["ServiceName"] == s))
                .map(metadata)
                .collect();
            return Ok(json!({ "ServiceSpecificCredentials": shown }));
        }
        let password = || self.host.ids.alnum(44);
        let out = if op == "CreateServiceSpecificCredential" {
            let service = required(input, "ServiceName")?;
            if !SERVICES.contains(&service) {
                return Err(
                    no_such_entity(format!("Service {service} is not supported."))
                        .with_code("NotSupportedService"),
                );
            }
            if input.body_str("CredentialAgeDays").is_some() {
                return Err(
                    CloudError::invalid("MCLE does not expire service credentials")
                        .with_code("ValidationError"),
                );
            }
            let same = held.iter().filter(|c| c["ServiceName"] == service).count();
            if same >= PER_SERVICE {
                return Err(conflict(
                    "LimitExceeded",
                    format!("Cannot exceed quota for credentials per service: {PER_SERVICE}"),
                ));
            }
            let c = json!({
                "CreateDate": stamp(self.host.clock.now()),
                "ServiceName": service,
                "ServiceUserName": format!("{}-at-{}", user.name, account(ctx)),
                "ServicePassword": password(),
                "ServiceSpecificCredentialId":
                    format!("ACCA{}", self.host.ids.pick_alphabet(17, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567")),
                "UserName": user.name,
                "Status": "Active",
            });
            held.push(c.clone());
            json!({ "ServiceSpecificCredential": c })
        } else {
            let id = required(input, "ServiceSpecificCredentialId")?;
            let at = held
                .iter()
                .position(|c| c["ServiceSpecificCredentialId"] == id)
                .ok_or_else(|| no_such_entity(format!("The credential {id} cannot be found.")))?;
            match op {
                "UpdateServiceSpecificCredential" => {
                    let status = required(input, "Status")?;
                    if !matches!(status, "Active" | "Inactive") {
                        return Err(CloudError::invalid("Status must be Active or Inactive")
                            .with_code("ValidationError"));
                    }
                    held[at]["Status"] = json!(status);
                    json!({})
                }
                "ResetServiceSpecificCredential" => {
                    held[at]["ServicePassword"] = json!(password());
                    json!({ "ServiceSpecificCredential": held[at] })
                }
                _ => {
                    held.remove(at);
                    json!({})
                }
            }
        };
        body["_service"] = json!(held);
        self.save(ctx, user, body)?;
        Ok(out)
    }

    fn report_rows(&self, ctx: &RequestContext) -> String {
        let account = account(ctx);
        let mut csv = String::from("user,arn,user_creation_time,password_enabled,password_last_used,password_last_changed,password_next_rotation,mfa_active,access_key_1_active,access_key_1_last_rotated,access_key_1_last_used_date,access_key_1_last_used_region,access_key_1_last_used_service,access_key_2_active,access_key_2_last_rotated,access_key_2_last_used_date,access_key_2_last_used_region,access_key_2_last_used_service,cert_1_active,cert_1_last_rotated,cert_2_active,cert_2_last_rotated\n");
        csv.push_str(&format!(
            "<root_account>,arn:aws:iam::{account}:root,N/A,not_supported,no_information,not_supported,not_supported,false,false,N/A,N/A,N/A,N/A,false,N/A,N/A,N/A,N/A,false,N/A,false,N/A\n"
        ));
        let devices = mcle_cloud_aws::mfa::list(&self.host, &ctx.sandbox, &account);
        for u in self.all(ctx, "user") {
            let login = !u.body["_login"].is_null();
            let mfa = devices
                .iter()
                .any(|d| d.user_id.as_deref() == u.body["UserId"].as_str());
            let mut row = vec![
                u.name.clone(),
                u.body["Arn"].as_str().unwrap_or_default().to_string(),
                stamp(u.created),
                login.to_string(),
                if login { "no_information" } else { "N/A" }.to_string(),
                u.body["_login"]["CreateDate"]
                    .as_str()
                    .unwrap_or("N/A")
                    .to_string(),
                "N/A".to_string(),
                mfa.to_string(),
            ];
            let held = keys::for_user(&self.host, &account, &u.name);
            for i in 0..2 {
                let key = held.get(i);
                row.push(key.is_some_and(|k| k.status == "Active").to_string());
                row.push(key.map_or_else(|| "N/A".into(), |k| k.create_date.clone()));
                row.extend(["N/A", "N/A", "N/A"].map(String::from));
            }
            let certificates = array(&u.body["_signing"]);
            for i in 0..2 {
                let c = certificates.get(i);
                row.push(c.is_some_and(|c| c["Status"] == "Active").to_string());
                row.push(
                    c.and_then(|c| c["UploadDate"].as_str())
                        .unwrap_or("N/A")
                        .to_string(),
                );
            }
            csv.push_str(&row.join(","));
            csv.push('\n');
        }
        csv
    }

    fn credential_report(&self, ctx: &RequestContext, op: &str) -> Result<Value, CloudError> {
        let store: Store<Value> = Store::new(self.host.state.clone(), "aws-iam-account");
        let key = format!("{}/credential-report", account(ctx));
        let now = self.host.clock.now();
        let current = store.get(&ctx.sandbox, &key).filter(|r| {
            r["GeneratedTime"]
                .as_str()
                .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
                .is_some_and(|t| (now - t).whole_seconds() < REPORT_LIFETIME)
        });
        if op == "GenerateCredentialReport" {
            if current.is_some() {
                return Ok(json!({"State": "COMPLETE"}));
            }
            let report = json!({
                "Content": STANDARD.encode(self.report_rows(ctx)),
                "ReportFormat": "text/csv",
                "GeneratedTime": stamp(now),
            });
            store.put(&ctx.sandbox, &key, &report)?;
            return Ok(json!({
                "State": "STARTED",
                "Description": "No report exists. Starting a new report generation task",
            }));
        }
        current.ok_or_else(|| {
            CloudError::not_found("The credential report is not present.")
                .with_code("ReportNotPresent")
        })
    }

    fn authorization_details(&self, ctx: &RequestContext, input: &OpInput) -> Value {
        let filter: Vec<String> = match &input.body["Filter"] {
            Value::Array(a) => a
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
            v => v["member"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .or_else(|| v.as_str().map(|s| vec![s.to_string()]))
                .or_else(|| v["member"].as_str().map(|s| vec![s.to_string()]))
                .unwrap_or_default(),
        };
        let wants = |k: &str| filter.is_empty() || filter.iter().any(|f| f == k);
        let mut all: Vec<(usize, Value)> = Vec::new();
        if wants("User") {
            for u in self.all(ctx, "user") {
                let mut d = detail(&u, "UserPolicyList");
                d["GroupList"] = json!(array(&u.body["_groups"]));
                all.push((0, d));
            }
        }
        if wants("Group") {
            for g in self.all(ctx, "group") {
                all.push((1, detail(&g, "GroupPolicyList")));
            }
        }
        if wants("Role") {
            for r in self.all(ctx, "role") {
                let mut d = detail(&r, "RolePolicyList");
                if let Some(doc) = r.body.get("AssumeRolePolicyDocument") {
                    d["AssumeRolePolicyDocument"] = document(doc);
                }
                let profiles: Vec<Value> = self
                    .all(ctx, "instance_profile")
                    .iter()
                    .filter(|p| {
                        array(&p.body["_roles"])
                            .iter()
                            .any(|x| x == r.name.as_str())
                    })
                    .map(|p| self.profile_view(ctx, p))
                    .collect();
                d["InstanceProfileList"] = json!(profiles);
                all.push((2, d));
            }
        }
        if wants("LocalManagedPolicy") {
            for p in self.all(ctx, "policy") {
                let mut d = crate::more::view(&p);
                let default = d["DefaultVersionId"].as_str().unwrap_or("v1").to_string();
                let versions: Vec<Value> = match p.body["_versions"].as_array() {
                    Some(v) => v.clone(),
                    None => vec![json!({
                        "VersionId": "v1",
                        "CreateDate": stamp(p.created),
                        "Document": p.body["_PolicyDocument"],
                    })],
                }
                .into_iter()
                .map(|v| {
                    json!({
                        "VersionId": v["VersionId"],
                        "CreateDate": v["CreateDate"],
                        "Document": document(&v["Document"]),
                        "IsDefaultVersion": v["VersionId"] == default.as_str(),
                    })
                })
                .collect();
                d["PolicyVersionList"] = json!(versions);
                all.push((3, d));
            }
        }
        let tagged: Vec<Value> = all
            .into_iter()
            .map(|(kind, v)| json!({"kind": kind, "value": v}))
            .collect();
        let mut out = page(input, "Items", tagged);
        let items = out.as_object_mut().and_then(|o| o.remove("Items"));
        let items = array(&items.unwrap_or_default());
        for (kind, member) in [
            "UserDetailList",
            "GroupDetailList",
            "RoleDetailList",
            "Policies",
        ]
        .into_iter()
        .enumerate()
        {
            let of_kind: Vec<Value> = items
                .iter()
                .filter(|i| i["kind"] == kind)
                .map(|i| i["value"].clone())
                .collect();
            out[member] = Value::Array(of_kind);
        }
        out
    }
}
