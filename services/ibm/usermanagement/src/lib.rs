#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::records::{self, Kind, Records};
use mcle_sdk::{
    CloudAdapter, CloudError, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

static USER: Kind = Kind {
    key: "um-user",
    noun: "User",
};

const PROFILE_FIELDS: [&str; 5] = [
    "firstname",
    "lastname",
    "phonenumber",
    "altphonenumber",
    "state",
];

/// Users of an account: those invited. Callers authenticate with API keys of service IDs and
/// trusted profiles, so an invited user never signs in.
pub struct UserManagement {
    records: Records,
}

pub fn facade(host: &mcle_sdk::Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(UserManagement {
        records: Records::new(host),
    })
}

impl UserManagement {
    fn users(&self, ctx: &RequestContext, account: &str) -> Vec<Value> {
        self.records.children(ctx, &USER, "account_id", account)
    }

    fn user(&self, ctx: &RequestContext, account: &str, iam_id: &str) -> Result<Value, CloudError> {
        self.users(ctx, account)
            .into_iter()
            .find(|u| u["iam_id"] == iam_id)
            .ok_or_else(|| mcle_cloud_ibm::access::not_found("User", iam_id))
    }

    fn invite(
        &self,
        ctx: &RequestContext,
        account: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        for f in ["iam_policy", "access_groups"] {
            if body.get(f).is_some_and(|v| !v.is_null()) {
                return Err(records::invalid(format!(
                    "MCLE does not support {f} on an invitation."
                )));
            }
        }
        let invited = body["users"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if invited.is_empty() || invited.len() > 100 {
            return Err(records::invalid(
                "users must hold between 1 and 100 entries",
            ));
        }
        let mut existing = self.users(ctx, account);
        let mut emails = Vec::new();
        for u in invited {
            let email = u["email"]
                .as_str()
                .filter(|e| e.contains('@'))
                .ok_or_else(|| records::invalid("Each user needs an email address"))?
                .to_ascii_lowercase();
            if emails.contains(&email) || existing.iter().any(|x| x["email"] == email.as_str()) {
                return Err(records::conflict(format!(
                    "{email} is already in the account"
                )));
            }
            emails.push(email);
        }
        let now = self.records.now();
        existing.clear();
        for email in emails {
            let id = self.records.uuid().replace('-', "");
            let iam_id = format!("IBMid-{id}");
            let user = json!({
                "id": id, "iam_id": iam_id, "realm": "IBMid", "user_id": email, "email": email,
                "firstname": "", "lastname": "", "state": "PROCESSING", "account_id": account,
                "phonenumber": "", "altphonenumber": "", "photo": "", "added_on": now,
            });
            self.records.create(ctx, &USER, &id, user)?;
            existing.push(json!({"email": email, "id": iam_id, "state": "PROCESSING"}));
        }
        Ok(OpOutput::json_status(202, json!({"resources": existing})))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for UserManagement {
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
        let account = input.param("account_id").unwrap_or_default();
        let iam_id = input.param("iam_id").unwrap_or_default();
        match meta.name {
            "invite_users" => self.invite(ctx, account, &input.body),
            "list_users" => {
                let search = input.query("search").or(input.query("user_id"));
                let items: Vec<Value> = self
                    .users(ctx, account)
                    .into_iter()
                    .filter(|u| search.is_none_or(|s| u["user_id"] == s))
                    .collect();
                Ok(OpOutput::json(json!({
                    "total_results": items.len(), "limit": 100, "first_url": null,
                    "next_url": null, "resources": items,
                })))
            }
            "get_user_profile" => Ok(OpOutput::json(self.user(ctx, account, iam_id)?)),
            "update_user_profile" => {
                let user = self.user(ctx, account, iam_id)?;
                let id = user["id"].as_str().unwrap_or_default();
                self.records.modify(ctx, &USER, id, |u| {
                    for f in PROFILE_FIELDS {
                        if let Some(v) = input.body.get(f).filter(|v| v.is_string()) {
                            u[f] = v.clone();
                        }
                    }
                    Ok(())
                })?;
                Ok(OpOutput::empty(204))
            }
            "remove_user" => {
                let user = self.user(ctx, account, iam_id)?;
                let id = user["id"].as_str().unwrap_or_default();
                self.records.delete(ctx, &USER, id)?;
                Ok(OpOutput::empty(204))
            }
            op => Err(CloudError::not_implemented("usermanagement", op)),
        }
    }
}
