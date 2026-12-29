//! Developer identities, the classic flow's tokens, and the identity records.

use crate::{
    invalid, not_authorized, required, scope, Identities, Identity, Pool, Result, FEDERATED,
};
use mcle_engine_directory::signer_name;
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

const TOKEN_SECS: i64 = 600;
/// The longest a developer may ask a token to live.
const MAX_TOKEN_SECS: i64 = 86_400;

fn conflict(message: &str) -> CloudError {
    crate::fail("ResourceConflictException", message)
}

fn not_found_identity(id: &str) -> CloudError {
    crate::fail(
        "ResourceNotFoundException",
        format!("Identity '{id}' not found."),
    )
}

impl Identity {
    pub(crate) fn authenticated(&self) -> bool {
        !self.logins.is_empty() || !self.developer.is_empty()
    }

    fn providers(&self, developer: Option<&str>) -> Vec<String> {
        let mut all: Vec<String> = self.logins.keys().cloned().collect();
        if let Some(p) = developer.filter(|_| !self.developer.is_empty()) {
            all.push(p.to_string());
        }
        all
    }
}

impl Identities {
    pub(crate) fn identity(&self, ctx: &RequestContext, id: &str) -> Result<(Identity, Pool)> {
        let identity = self
            .identities()
            .get(&ctx.sandbox, id)
            .ok_or_else(|| not_found_identity(id))?;
        let pool = self
            .pool(ctx, &identity.pool)
            .map_err(|_| not_found_identity(id))?;
        Ok((identity, pool))
    }

    /// The identity a developer user id is linked to in a pool.
    fn developer_identity(
        &self,
        ctx: &RequestContext,
        pool_id: &str,
        user: &str,
    ) -> Option<(String, Identity)> {
        self.identities()
            .list(&ctx.sandbox, "")
            .into_iter()
            .find(|(_, i)| i.pool == pool_id && i.developer.contains(user))
    }

    /// An OpenID token for an identity, signed with the identity pool's key.
    fn token(
        &self,
        ctx: &RequestContext,
        pool_id: &str,
        identity: &str,
        amr: Vec<String>,
        seconds: i64,
    ) -> Result<String> {
        let signer = mcle_identity::shared_signer(&signer_name(&ctx.sandbox, pool_id))
            .ok_or_else(|| CloudError::internal("could not create a signing key"))?;
        let now = self.dir.now();
        Ok(signer.sign(&json!({
            "iss": format!("https://{FEDERATED}"),
            "aud": pool_id,
            "sub": identity,
            "amr": amr,
            "iat": now,
            "exp": now + seconds,
        })))
    }

    /// Checks a token this pool issued, for `Logins` naming Cognito itself.
    pub(crate) fn own_token(
        &self,
        ctx: &RequestContext,
        pool_id: &str,
        token: &str,
    ) -> Result<Value> {
        let refused = || not_authorized("Invalid login token.");
        let claims = mcle_identity::shared_signer(&signer_name(&ctx.sandbox, pool_id))
            .and_then(|s| s.verify(token))
            .filter(|c| c["aud"] == pool_id)
            .ok_or_else(refused)?;
        if claims["exp"].as_i64().is_none_or(|e| e <= self.dir.now()) {
            return Err(not_authorized("Invalid login token. Token expired."));
        }
        Ok(claims)
    }

    pub(crate) fn open_id_token(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let id = required(body, "IdentityId")?;
        let (mut identity, pool) = self.identity(ctx, id)?;
        if pool.body["AllowClassicFlow"] != true {
            return Err(not_authorized(
                "Basic (classic) flow is not enabled for this identity pool.",
            ));
        }
        self.prove(ctx, id, &mut identity, &pool, &body["Logins"])?;
        let amr = self.amr(&identity, &pool);
        let token = self.token(ctx, &identity.pool, id, amr, TOKEN_SECS)?;
        Ok(json!({"IdentityId": id, "Token": token}))
    }

    pub(crate) fn amr(&self, identity: &Identity, pool: &Pool) -> Vec<String> {
        if !identity.authenticated() {
            return vec!["unauthenticated".into()];
        }
        let mut amr = vec!["authenticated".to_string()];
        amr.extend(identity.providers(pool.body["DeveloperProviderName"].as_str()));
        amr
    }

    pub(crate) fn developer_token(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool_id = required(body, "IdentityPoolId")?;
        let pool = self.pool(ctx, pool_id)?;
        let provider = pool.body["DeveloperProviderName"].as_str();
        let logins = body["Logins"]
            .as_object()
            .filter(|l| !l.is_empty())
            .ok_or_else(|| invalid("Logins is required"))?;
        let user = provider
            .and_then(|p| logins.get(p))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                invalid("Logins must name the developer provider of the identity pool")
            })?;
        if logins.len() > 1 {
            return Err(invalid(
                "MCLE links only the developer provider through this operation",
            ));
        }
        let seconds = match body["TokenDuration"].as_i64() {
            None => 900,
            Some(n) if (1..=MAX_TOKEN_SECS).contains(&n) => n,
            Some(_) => return Err(invalid("Invalid TokenDuration")),
        };
        let known = self.developer_identity(ctx, pool_id, user);
        let id = match (known, body["IdentityId"].as_str()) {
            (Some((id, _)), None) => id,
            (Some((id, _)), Some(given)) if id == given => id,
            (Some(_), Some(_)) => {
                return Err(crate::fail(
                    "DeveloperUserAlreadyRegisteredException",
                    "The developer user is already linked to another identity.",
                ))
            }
            (None, given) => {
                let id = match given {
                    Some(given) => given.to_string(),
                    None => self.new_identity(ctx, pool_id, &pool, BTreeMap::new())?,
                };
                let (mut identity, _) = self.identity(ctx, &id)?;
                if identity.pool != pool_id {
                    return Err(not_found_identity(&id));
                }
                identity.developer.insert(user.to_string());
                identity.modified = self.dir.now();
                self.identities().put(&ctx.sandbox, &id, &identity)?;
                id
            }
        };
        let (identity, _) = self.identity(ctx, &id)?;
        let amr = self.amr(&identity, &pool);
        let token = self.token(ctx, pool_id, &id, amr, seconds)?;
        Ok(json!({"IdentityId": id, "Token": token}))
    }

    pub(crate) fn lookup_developer(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool_id = required(body, "IdentityPoolId")?;
        self.pool(ctx, pool_id)?;
        let user = body["DeveloperUserIdentifier"].as_str();
        let (id, identity) = match (body["IdentityId"].as_str(), user) {
            (Some(id), user) => {
                let (identity, _) = self.identity(ctx, id)?;
                if identity.pool != pool_id {
                    return Err(not_found_identity(id));
                }
                if user.is_some_and(|u| !identity.developer.contains(u)) {
                    return Err(conflict("The identifiers do not belong together."));
                }
                (id.to_string(), identity)
            }
            (None, Some(user)) => self
                .developer_identity(ctx, pool_id, user)
                .ok_or_else(|| not_found_identity(user))?,
            (None, None) => {
                return Err(invalid(
                    "Either IdentityId or DeveloperUserIdentifier is required",
                ))
            }
        };
        Ok(json!({"IdentityId": id, "DeveloperUserIdentifierList": identity.developer}))
    }

    pub(crate) fn merge_developer(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool_id = required(body, "IdentityPoolId")?;
        let pool = self.pool(ctx, pool_id)?;
        if pool.body["DeveloperProviderName"] != required(body, "DeveloperProviderName")? {
            return Err(invalid("Unknown DeveloperProviderName"));
        }
        let find = |user: &str| {
            self.developer_identity(ctx, pool_id, user)
                .ok_or_else(|| not_found_identity(user))
        };
        let (from_id, from) = find(required(body, "SourceUserIdentifier")?)?;
        let (to_id, mut to) = find(required(body, "DestinationUserIdentifier")?)?;
        if from_id != to_id {
            if from
                .logins
                .iter()
                .any(|(p, s)| to.logins.get(p).is_some_and(|t| t != s))
            {
                return Err(conflict(
                    "Both identities have a login with the same provider.",
                ));
            }
            to.logins.extend(from.logins);
            to.developer.extend(from.developer);
            to.modified = self.dir.now();
            self.identities().put(&ctx.sandbox, &to_id, &to)?;
            self.identities().delete(&ctx.sandbox, &from_id);
        }
        Ok(json!({ "IdentityId": to_id }))
    }

    pub(crate) fn unlink_developer(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool_id = required(body, "IdentityPoolId")?;
        let id = required(body, "IdentityId")?;
        let (mut identity, pool) = self.identity(ctx, id)?;
        if identity.pool != pool_id
            || pool.body["DeveloperProviderName"] != required(body, "DeveloperProviderName")?
            || !identity
                .developer
                .remove(required(body, "DeveloperUserIdentifier")?)
        {
            return Err(conflict("The identifiers do not belong together."));
        }
        identity.modified = self.dir.now();
        self.identities().put(&ctx.sandbox, id, &identity)?;
        Ok(json!({}))
    }

    pub(crate) fn unlink(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let id = required(body, "IdentityId")?;
        let (mut identity, pool) = self.identity(ctx, id)?;
        let logins = self.logins(ctx, &identity.pool, &pool, &body["Logins"])?;
        if logins.is_empty()
            || logins
                .iter()
                .any(|(p, l)| identity.logins.get(p) != Some(&l.subject))
        {
            return Err(not_authorized("Invalid login token."));
        }
        let remove = body["LoginsToRemove"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| invalid("LoginsToRemove is required"))?;
        for p in remove.iter().filter_map(Value::as_str) {
            identity.logins.remove(p);
        }
        identity.modified = self.dir.now();
        self.identities().put(&ctx.sandbox, id, &identity)?;
        Ok(json!({}))
    }

    fn identity_view(&self, id: &str, identity: &Identity, developer: Option<&str>) -> Value {
        json!({
            "IdentityId": id,
            "Logins": identity.providers(developer),
            "CreationDate": identity.created,
            "LastModifiedDate": identity.modified.max(identity.created),
        })
    }

    pub(crate) fn describe_identity(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let id = required(body, "IdentityId")?;
        let (identity, pool) = self.identity(ctx, id)?;
        Ok(self.identity_view(id, &identity, pool.body["DeveloperProviderName"].as_str()))
    }

    pub(crate) fn list_identities(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool_id = required(body, "IdentityPoolId")?;
        let pool = self.pool(ctx, pool_id)?;
        let developer = pool.body["DeveloperProviderName"].as_str();
        let limit = body["MaxResults"].as_u64().unwrap_or(60).clamp(1, 60);
        let from = body["NextToken"]
            .as_str()
            .and_then(|t| t.parse::<usize>().ok())
            .unwrap_or(0);
        let all: Vec<Value> = self
            .identities()
            .list(&ctx.sandbox, "")
            .into_iter()
            .filter(|(_, i)| i.pool == pool_id)
            .map(|(id, i)| self.identity_view(&id, &i, developer))
            .collect();
        let page: Vec<&Value> = all
            .iter()
            .skip(from)
            .take(usize::try_from(limit).unwrap_or(60))
            .collect();
        let mut out = json!({"IdentityPoolId": pool_id, "Identities": page});
        let next = from.saturating_add(page.len());
        if next < all.len() {
            out["NextToken"] = json!(next.to_string());
        }
        Ok(out)
    }

    pub(crate) fn delete_identities(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let ids = body["IdentityIdsToDelete"]
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= 60)
            .ok_or_else(|| invalid("IdentityIdsToDelete must name 1 to 60 identities"))?;
        let mut unprocessed = Vec::new();
        for id in ids.iter().filter_map(Value::as_str) {
            match self.identity(ctx, id) {
                Ok(_) => {
                    self.identities().delete(&ctx.sandbox, id);
                }
                Err(_) => unprocessed.push(json!({"IdentityId": id, "ErrorCode": "AccessDenied"})),
            }
        }
        Ok(json!({ "UnprocessedIdentityIds": unprocessed }))
    }

    /// The pool a tagging ARN names, and its tags after `op`.
    pub(crate) fn tags(&self, ctx: &RequestContext, body: &Value, op: &str) -> Result<Value> {
        let arn = required(body, "ResourceArn")?;
        let (account, region) = scope(ctx);
        let id = arn
            .strip_prefix(&format!(
                "arn:aws:cognito-identity:{region}:{account}:identitypool/"
            ))
            .ok_or_else(|| invalid("Invalid ResourceArn"))?;
        let mut pool = self.pool(ctx, id)?;
        let mut tags: Map<String, Value> = pool.body["IdentityPoolTags"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        match op {
            "ListTagsForResource" => return Ok(json!({ "Tags": tags })),
            "TagResource" => tags.extend(
                body["Tags"]
                    .as_object()
                    .cloned()
                    .ok_or_else(|| invalid("Tags is required"))?,
            ),
            _ => {
                for k in body["TagKeys"].as_array().into_iter().flatten() {
                    tags.remove(k.as_str().unwrap_or_default());
                }
            }
        }
        pool.body["IdentityPoolTags"] = Value::Object(tags);
        self.save(ctx, id, &pool)?;
        Ok(json!({}))
    }

    pub(crate) fn principal_tags(
        &self,
        ctx: &RequestContext,
        body: &Value,
        set: bool,
    ) -> Result<Value> {
        let id = required(body, "IdentityPoolId")?;
        let provider = required(body, "IdentityProviderName")?;
        let mut pool = self.pool(ctx, id)?;
        if set {
            let record = json!({
                "UseDefaults": body["UseDefaults"] == true,
                "PrincipalTags": body["PrincipalTags"].as_object().cloned().unwrap_or_default(),
            });
            if !pool.principal_tags.is_object() {
                pool.principal_tags = json!({});
            }
            pool.principal_tags[provider] = record;
            self.save(ctx, id, &pool)?;
        }
        let mut out = match &pool.principal_tags[provider] {
            Value::Null => json!({"UseDefaults": false, "PrincipalTags": {}}),
            v => v.clone(),
        };
        out["IdentityPoolId"] = json!(id);
        out["IdentityProviderName"] = json!(provider);
        Ok(out)
    }
}
