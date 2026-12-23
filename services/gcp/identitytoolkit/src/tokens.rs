//! Firebase ID tokens (RS256, one key per sandbox) and refresh tokens.

use crate::{fail, IdentityToolkit, Result};
use mcle_engine_directory::User;
use mcle_sdk::{RequestContext, SandboxId};
use serde_json::{json, Map, Value};

pub const ID_TOKEN_SECS: i64 = 3600;
const REFRESH_SECS: i64 = 365 * 24 * 3600;
pub const REFRESH: &str = "refresh";

fn signer_name(sb: &SandboxId) -> String {
    format!("identitytoolkit/{}", sb.0)
}

pub fn jwks(sb: &SandboxId) -> Value {
    mcle_identity::shared_signer(&signer_name(sb)).map_or_else(|| json!({"keys": []}), |s| s.jwks())
}

fn issuer(project: &str) -> String {
    format!("https://securetoken.google.com/{project}")
}

/// Claims Firebase sets itself, which custom claims may not replace.
pub const RESERVED: &[&str] = &[
    "acr",
    "amr",
    "at_hash",
    "aud",
    "auth_time",
    "azp",
    "cnf",
    "c_hash",
    "email",
    "email_verified",
    "exp",
    "firebase",
    "iat",
    "iss",
    "jti",
    "nbf",
    "nonce",
    "sub",
    "user_id",
];

impl IdentityToolkit {
    fn id_token(
        &self,
        ctx: &RequestContext,
        project: &str,
        user: &User,
        provider: &str,
        auth_time: i64,
    ) -> Result<String> {
        let now = self.dir.now();
        let mut claims: Map<String, Value> = user
            .attributes
            .get("customAttributes")
            .and_then(|c| serde_json::from_str(c).ok())
            .unwrap_or_default();
        claims.retain(|k, _| !RESERVED.contains(&k.as_str()));
        let mut firebase = json!({"identities": {}, "sign_in_provider": provider});
        if let Some(email) = user.attributes.get("email") {
            firebase["identities"]["email"] = json!([email]);
            claims.insert("email".into(), json!(email));
            claims.insert("email_verified".into(), json!(verified(user)));
        }
        for (claim, attribute) in [("name", "displayName"), ("picture", "photoUrl")] {
            if let Some(v) = user.attributes.get(attribute) {
                claims.insert(claim.into(), json!(v));
            }
        }
        for (k, v) in [
            ("iss", json!(issuer(project))),
            ("aud", json!(project)),
            ("auth_time", json!(auth_time)),
            ("user_id", json!(user.id)),
            ("sub", json!(user.id)),
            ("iat", json!(now)),
            ("exp", json!(now + ID_TOKEN_SECS)),
            ("firebase", firebase),
        ] {
            claims.insert(k.into(), v);
        }
        mcle_identity::shared_signer(&signer_name(&ctx.sandbox))
            .map(|s| s.sign(&Value::Object(claims)))
            .filter(|t| !t.is_empty())
            .ok_or_else(|| fail("INTERNAL_ERROR"))
    }

    /// An ID token and a new refresh token for `user`.
    pub(crate) fn session(
        &self,
        ctx: &RequestContext,
        project: &str,
        user: &User,
        provider: &str,
        auth_time: i64,
    ) -> Result<Value> {
        let refresh = self
            .dir
            .issue_grant(
                &ctx.sandbox,
                &crate::accounts::pool(project),
                REFRESH,
                &user.id,
                json!({"provider": provider, "auth_time": auth_time}),
                REFRESH_SECS,
            )
            .map_err(crate::directory)?;
        Ok(json!({
            "idToken": self.id_token(ctx, project, user, provider, auth_time)?,
            "refreshToken": refresh,
            "expiresIn": ID_TOKEN_SECS.to_string(),
            "localId": user.id,
        }))
    }

    /// The user an ID token of this project stands for, and how they signed in. A token stops
    /// working when the account is disabled, deleted or has its sessions revoked.
    pub(crate) fn signed_in(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
    ) -> Result<(User, String, i64)> {
        let invalid = || fail("INVALID_ID_TOKEN");
        let claims = body["idToken"]
            .as_str()
            .and_then(|t| mcle_identity::shared_signer(&signer_name(&ctx.sandbox))?.verify(t))
            .ok_or_else(invalid)?;
        if claims["iss"] != issuer(project) || claims["aud"] != project {
            return Err(invalid());
        }
        if claims["exp"].as_i64().is_none_or(|e| e <= self.dir.now()) {
            return Err(fail("TOKEN_EXPIRED"));
        }
        let user = self
            .dir
            .user(
                &ctx.sandbox,
                &crate::accounts::pool(project),
                claims["sub"].as_str().ok_or_else(invalid)?,
            )
            .map_err(|_| fail("USER_NOT_FOUND"))?;
        if !user.enabled {
            return Err(fail("USER_DISABLED"));
        }
        if claims["iat"].as_i64().unwrap_or(0) < valid_since(&user) {
            return Err(fail("TOKEN_EXPIRED"));
        }
        let provider = claims["firebase"]["sign_in_provider"]
            .as_str()
            .unwrap_or("password")
            .to_string();
        let auth_time = claims["auth_time"].as_i64().unwrap_or(0);
        Ok((user, provider, auth_time))
    }

    pub(crate) fn refresh(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
    ) -> Result<Value> {
        if body["grant_type"] != "refresh_token" {
            return Err(fail("INVALID_GRANT_TYPE"));
        }
        let token = body["refresh_token"]
            .as_str()
            .ok_or_else(|| fail("MISSING_REFRESH_TOKEN"))?;
        let pool = crate::accounts::pool(project);
        let grant = self
            .dir
            .grant(&ctx.sandbox, &pool, REFRESH, token)
            .ok_or_else(|| fail("INVALID_REFRESH_TOKEN"))?;
        let user = self
            .dir
            .user(&ctx.sandbox, &pool, &grant.username)
            .map_err(|_| fail("USER_NOT_FOUND"))?;
        if !user.enabled {
            return Err(fail("USER_DISABLED"));
        }
        if grant.issued < valid_since(&user) {
            return Err(fail("TOKEN_EXPIRED"));
        }
        let id_token = self.id_token(
            ctx,
            project,
            &user,
            grant.data["provider"].as_str().unwrap_or("password"),
            grant.data["auth_time"].as_i64().unwrap_or(0),
        )?;
        Ok(json!({
            "access_token": id_token,
            "id_token": id_token,
            "refresh_token": token,
            "expires_in": ID_TOKEN_SECS.to_string(),
            "token_type": "Bearer",
            "user_id": user.id,
            "project_id": project,
        }))
    }
}

pub fn verified(user: &User) -> bool {
    user.attributes
        .get("emailVerified")
        .is_some_and(|v| v == "true")
}

pub fn valid_since(user: &User) -> i64 {
    user.attributes
        .get("validSince")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}
