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
        if let Some(meta) = gen::OPS
            .get(op.0 as usize)
            .filter(|m| m.name.contains("claim_rule"))
        {
            return self.claim_rule(ctx, meta.name, &input);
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
