#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::access::{self, not_found};
use mcle_cloud_ibm::{tokens, DEFAULT_ACCOUNT};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub struct IamIdentity {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(IamIdentity { host: host.clone() })
}

fn unlocked(record: &Value) -> Result<(), CloudError> {
    if record["locked"] == true {
        return Err(CloudError::new(
            mcle_sdk::error::ErrorKind::Conflict,
            "The resource is locked and cannot be changed.",
        )
        .with_code("conflict"));
    }
    Ok(())
}

/// The account's IAM settings before anyone changes them.
fn default_settings(account: &str) -> Value {
    json!({"account_id": account, "entity_tag": "1-mcle",
        "restrict_create_service_id": "NOT_SET", "restrict_create_platform_apikey": "NOT_SET",
        "allowed_ip_addresses": "", "mfa": "NONE",
        "session_expiration_in_seconds": "NOT_SET", "session_invalidation_in_seconds": "NOT_SET",
        "max_sessions_per_identity": "NOT_SET",
        "system_access_token_expiration_in_seconds": "NOT_SET",
        "system_refresh_token_expiration_in_seconds": "NOT_SET",
        "restrict_user_list_visibility": "NOT_RESTRICTED", "user_mfa": [],
        "restrict_user_domains": [], "history": []})
}

/// Account settings (stored, not enforced) and the compute resources linked to a profile.
impl IamIdentity {
    fn settings(
        &self,
        ctx: &RequestContext,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (h, sb) = (&self.host, &ctx.sandbox);
        let account = input.param("account_id").unwrap_or_default();
        let mut v = access::get(h, sb, "account-settings", account)
            .unwrap_or_else(|| default_settings(account));
        if name == "update_account_settings" {
            let tag = input.header("if-match").unwrap_or_default();
            if tag != "*" && v["entity_tag"] != tag {
                return Err(CloudError::new(
                    mcle_sdk::error::ErrorKind::Conflict,
                    "The entity tag does not match the current settings.",
                )
                .with_code("conflict")
                .with_status(412));
            }
            let known: Vec<String> = default_settings(account)
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| k.clone())
                .filter(|k| !matches!(k.as_str(), "account_id" | "entity_tag" | "history"))
                .collect();
            for (k, x) in input.body.as_object().into_iter().flatten() {
                if !known.contains(k) {
                    return Err(CloudError::invalid(format!("Unknown setting {k}.")));
                }
                v[k.as_str()] = x.clone();
            }
            let n = v["entity_tag"]
                .as_str()
                .and_then(|t| t.split('-').next())
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(1);
            v["entity_tag"] = json!(format!("{}-mcle", n + 1));
            access::put(h, sb, "account-settings", account, &v)?;
        }
        Ok(OpOutput::json(v))
    }

    fn link(
        &self,
        ctx: &RequestContext,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (h, sb) = (&self.host, &ctx.sandbox);
        let profile = input.param("profile_id").unwrap_or_default();
        access::get(h, sb, "profile", profile).ok_or_else(|| not_found("Profile", profile))?;
        let id = input.param("link_id").unwrap_or_default();
        let all = || {
            access::all(h, sb, "profile-link")
                .into_iter()
                .filter(|l| l["_profile"] == profile)
                .collect::<Vec<_>>()
        };
        let view = |mut l: Value| {
            if let Some(o) = l.as_object_mut() {
                o.remove("_profile");
            }
            l
        };
        let found = || {
            all()
                .into_iter()
                .find(|l| l["id"] == id)
                .ok_or_else(|| not_found("Link", id))
        };
        Ok(match name {
            "list_links" => {
                OpOutput::json(json!({"links": all().into_iter().map(view).collect::<Vec<_>>()}))
            }
            "get_link" => OpOutput::json(view(found()?)),
            "delete_link" => {
                found()?;
                access::delete(h, sb, "profile-link", id);
                OpOutput::empty(204)
            }
            _ => {
                let body = &input.body;
                let cr_type = body["cr_type"].as_str().unwrap_or_default();
                if !matches!(cr_type, "VSI" | "IKS_SA" | "ROKS_SA" | "CE" | "BMS") {
                    return Err(CloudError::invalid(
                        "cr_type must be VSI, BMS, IKS_SA, ROKS_SA or CE.",
                    ));
                }
                let target = &body["link"];
                if target["crn"].as_str().is_none_or(str::is_empty) {
                    return Err(CloudError::invalid("link.crn is required."));
                }
                if all()
                    .iter()
                    .any(|l| l["cr_type"] == cr_type && l["link"] == *target)
                {
                    return Err(CloudError::new(
                        mcle_sdk::error::ErrorKind::Conflict,
                        "The link already exists.",
                    )
                    .with_code("conflict"));
                }
                let new_id = format!("Link-{}", h.ids.uuid());
                let now = access::now(h);
                let l = json!({"id": new_id, "entity_tag": "1-mcle", "created_at": now,
                    "modified_at": now, "name": body["name"].as_str().unwrap_or_default(),
                    "cr_type": cr_type, "link": target, "_profile": profile});
                access::put(h, sb, "profile-link", &new_id, &l)?;
                OpOutput::json_status(201, view(l))
            }
        })
    }
}

/// A trusted profile's claim rules.
impl IamIdentity {
    fn claim_rule(
        &self,
        ctx: &RequestContext,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (h, sb) = (&self.host, &ctx.sandbox);
        let profile = input.param("profile_id").unwrap_or_default();
        access::get(h, sb, "profile", profile).ok_or_else(|| not_found("Profile", profile))?;
        let id = input.param("rule_id").unwrap_or_default();
        let found = || {
            access::get(h, sb, "claim-rule", id)
                .filter(|r| r["_profile"] == profile)
                .ok_or_else(|| not_found("Rule", id))
        };
        let view = |mut r: Value| {
            if let Some(o) = r.as_object_mut() {
                o.remove("_profile");
            }
            r
        };
        Ok(match name {
            "list_claim_rules" => {
                let rules: Vec<Value> = access::all(h, sb, "claim-rule")
                    .into_iter()
                    .filter(|r| r["_profile"] == profile)
                    .map(view)
                    .collect();
                OpOutput::json(json!({ "rules": rules }))
            }
            "get_claim_rule" => OpOutput::json(view(found()?)),
            "delete_claim_rule" => {
                found()?;
                access::delete(h, sb, "claim-rule", id);
                OpOutput::empty(204)
            }
            verb => {
                let body = &input.body;
                let complete = |c: &Value| {
                    ["claim", "operator", "value"]
                        .iter()
                        .all(|k| c[*k].as_str().is_some_and(|v| !v.is_empty()))
                };
                let conditions = body["conditions"].as_array();
                let from = match body["type"].as_str() {
                    Some("Profile-SAML") => "realm_name",
                    Some("Profile-CR") => "cr_type",
                    _ => {
                        return Err(CloudError::invalid(
                            "type must be Profile-SAML or Profile-CR.",
                        ))
                    }
                };
                if body[from].as_str().is_none_or(str::is_empty)
                    || !conditions.is_some_and(|c| !c.is_empty() && c.iter().all(complete))
                {
                    return Err(CloudError::invalid(format!(
                        "A rule needs {from} and complete conditions."
                    )));
                }
                let now = access::now(h);
                let creating = verb == "create_claim_rule";
                let mut rule = if creating {
                    json!({"id": format!("ClaimRule-{}", h.ids.uuid()), "_profile": profile,
                        "entity_tag": "1-mcle", "created_at": now})
                } else {
                    found()?
                };
                for k in [
                    "name",
                    "type",
                    "realm_name",
                    "cr_type",
                    "expiration",
                    "conditions",
                ] {
                    if !body[k].is_null() {
                        rule[k] = body[k].clone();
                    }
                }
                rule["modified_at"] = json!(now);
                let id = rule["id"].as_str().unwrap_or_default().to_string();
                access::put(h, sb, "claim-rule", &id, &rule)?;
                OpOutput::json_status(if creating { 201 } else { 200 }, view(rule))
            }
        })
    }
}

impl IamIdentity {
    /// Service IDs, API keys and trusted profiles.
    fn manage(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let (h, sb) = (&self.host, &ctx.sandbox);
        // `(record kind, id prefix, crn type, list field)`
        let (kind, prefix, crn_ty, list) = match meta.name {
            n if n.contains("service_id") => ("serviceid", "ServiceId", "serviceid", "serviceids"),
            n if n.contains("api_key") => ("apikey", "ApiKey", "apikey", "apikeys"),
            _ => ("profile", "Profile", "profile", "profiles"),
        };
        let id = input
            .param("id")
            .or(input.param("profile_id"))
            .unwrap_or_default()
            .to_string();
        let get = || access::get(h, sb, kind, &id).ok_or_else(|| not_found(prefix, &id));
        let public = |mut v: Value| {
            if let Some(o) = v.as_object_mut() {
                o.remove("apikey");
            }
            v
        };
        let now = access::now(h);
        Ok(match meta.name.split('_').next().unwrap_or_default() {
            "create" => {
                let account = input
                    .body_str("account_id")
                    .unwrap_or(DEFAULT_ACCOUNT)
                    .to_string();
                let uuid = h.ids.uuid().to_string();
                let new_id = format!("{prefix}-{uuid}");
                let mut v = json!({
                    "id": new_id, "entity_tag": "1-mcle", "locked": false,
                    "crn": format!("crn:v1:bluemix:public:iam-identity::a/{account}::{crn_ty}:{new_id}"),
                    "created_at": now, "modified_at": now, "account_id": account,
                    "name": input.body.get("name").cloned().unwrap_or(json!("")),
                    "description": input.body.get("description").cloned().unwrap_or(json!("")),
                });
                match kind {
                    "apikey" => {
                        let owner = input.body_str("iam_id").unwrap_or_default();
                        v["iam_id"] = json!(owner);
                        v["created_by"] = json!(ctx.principal.id);
                        v["apikey"] = json!(h.ids.alnum(44));
                    }
                    _ => v["iam_id"] = json!(format!("iam-{new_id}")),
                }
                access::put(h, sb, kind, &new_id, &v)?;
                OpOutput::json_status(201, v)
            }
            "list" => {
                let account = input.query("account_id");
                let iam_id = input.query("iam_id");
                let items: Vec<Value> = access::all(h, sb, kind)
                    .into_iter()
                    .filter(|r| {
                        account.is_none_or(|a| r["account_id"] == a)
                            && iam_id.is_none_or(|i| r["iam_id"] == i)
                    })
                    .map(public)
                    .collect();
                let mut out = json!({"offset": 0, "limit": 20});
                out[list] = Value::Array(items);
                OpOutput::json(out)
            }
            "get" => OpOutput::json(public(get()?)).with_header("etag", "1-mcle"),
            "lock" | "unlock" => {
                let mut v = get()?;
                v["locked"] = json!(meta.name.starts_with("lock"));
                access::put(h, sb, kind, &id, &v)?;
                OpOutput::empty(204)
            }
            "update" => {
                let mut v = get()?;
                unlocked(&v)?;
                for k in ["name", "description"] {
                    if let Some(x) = input.body.get(k) {
                        v[k] = x.clone();
                    }
                }
                v["modified_at"] = json!(now);
                access::put(h, sb, kind, &id, &v)?;
                OpOutput::json(public(v))
            }
            "delete" => {
                unlocked(&get()?)?;
                access::delete(h, sb, kind, &id);
                OpOutput::empty(204)
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for IamIdentity {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(meta) = gen::OPS
            .get(op.0 as usize)
            .filter(|m| m.name.contains("claim_rule"))
        {
            return self.claim_rule(ctx, meta.name, &input);
        }
        match gen::OPS.get(op.0 as usize).map(|m| m.name) {
            Some(n @ ("get_account_settings" | "update_account_settings")) => {
                return self.settings(ctx, n, &input)
            }
            Some(n @ ("create_link" | "list_links" | "get_link" | "delete_link")) => {
                return self.link(ctx, n, &input)
            }
            _ => {}
        }
        if op != gen::op::GET_TOKEN {
            return self.manage(ctx, op, &input);
        }
        let grant = input.body_str("grant_type").unwrap_or("");
        let profile = || {
            input
                .body_str("profile_id")
                .or(input.body_str("profile_name"))
                .or(input.body_str("profile_crn"))
                .ok_or_else(|| {
                    CloudError::invalid(
                        "Either profile_id, profile_name or profile_crn is required.",
                    )
                    .with_code("BXNIM0414E")
                })
        };
        let (iam_id, extra) = match grant {
            "urn:ibm:params:oauth:grant-type:apikey" => {
                let key = input
                    .body_str("apikey")
                    .filter(|k| !k.is_empty())
                    .ok_or_else(|| {
                        CloudError::invalid("Provided API key could not be found.")
                            .with_code("BXNIM0415E")
                    })?;
                let owner = access::apikey_owner(&self.host, key);
                (
                    owner.unwrap_or_else(|| tokens::service_id(key)),
                    Value::Null,
                )
            }
            // Compute-resource token (e.g. a Kubernetes or CI OIDC token) exchanged for a trusted profile.
            "urn:ibm:params:oauth:grant-type:cr-token" => {
                let cr = input
                    .body_str("cr_token")
                    .ok_or_else(|| "missing".to_string())
                    .and_then(|t| {
                        mcle_identity::federated_claims(t, self.host.clock.now().unix_timestamp())
                    })
                    .map_err(|_| {
                        CloudError::invalid("Provided CR token is invalid.").with_code("BXNIM0438E")
                    })?;
                (
                    tokens::profile_id(profile()?),
                    json!({"cr_iss": cr["iss"], "cr_sub": cr["sub"]}),
                )
            }
            "urn:ibm:params:oauth:grant-type:assume" => {
                (tokens::profile_id(profile()?), Value::Null)
            }
            "refresh_token" => {
                let now = self.host.clock.now().unix_timestamp();
                let c = input
                    .body_str("refresh_token")
                    .and_then(mcle_identity::jwt_claims)
                    .filter(|c| c["typ"] == "refresh" && c["exp"].as_i64().is_some_and(|e| e > now))
                    .ok_or_else(|| {
                        CloudError::invalid("Provided refresh token is invalid.")
                            .with_code("BXNIM0407E")
                    })?;
                (
                    c["iam_id"].as_str().unwrap_or_default().to_string(),
                    c["extra"].clone(),
                )
            }
            _ => {
                return Err(
                    CloudError::invalid(format!("Unsupported grant type `{grant}`."))
                        .with_code("BXNIM0109E"),
                )
            }
        };
        let (token, iat, exp) = tokens::access_token(
            &self.host,
            &ctx.public_base_url,
            &iam_id,
            grant,
            extra.clone(),
        );
        let refresh = tokens::sign(&json!({
            "typ": "refresh", "iam_id": iam_id, "extra": extra, "iat": iat,
            "exp": iat + tokens::REFRESH_LIFETIME_SECS,
        }));
        Ok(OpOutput::json(json!({
            "access_token": token,
            "refresh_token": refresh,
            "token_type": "Bearer",
            "expires_in": tokens::LIFETIME_SECS,
            "expiration": exp,
            "scope": "ibm openid",
        })))
    }
}
