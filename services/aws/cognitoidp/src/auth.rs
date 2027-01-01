//! Sign-in flows, the tokens they end in, and TOTP.

use crate::extras::Extra;
use crate::{
    bad_credentials, cognito_error, fail, invalid, no_such_user, not_authorized, pool_name, pools,
    required, srp, users, Cognito, Result,
};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use mcle_engine_directory::{secret_eq, Client, Pool, Totp, User, UserStatus};
use mcle_identity::RsaSigner;
use mcle_sdk::{CloudError, RequestContext};
use ring::rand::{SecureRandom, SystemRandom};
use ring::{digest, hmac};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub const API_SCOPE: &str = "aws.cognito.signin.user.admin";
const BASE32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const TOTP_STEP: i64 = 30;
/// Claims a Lambda trigger may neither add, change nor remove.
const RESERVED: &[&str] = &[
    "sub",
    "iss",
    "aud",
    "exp",
    "iat",
    "nbf",
    "jti",
    "origin_jti",
    "token_use",
    "auth_time",
    "client_id",
    "username",
    "cognito:username",
    "event_id",
    "scope",
];

pub fn secret_hash(secret: &str, username: &str, client_id: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    STANDARD.encode(hmac::sign(
        &key,
        format!("{username}{client_id}").as_bytes(),
    ))
}

/// Checks `given` against the hash of any of `usernames`, when the client has a secret.
pub fn check_secret_hash(client: &Client, usernames: &[&str], given: Option<&str>) -> Result<()> {
    let Some(secret) = &client.secret else {
        return Ok(());
    };
    let Some(given) = given else {
        return Err(not_authorized(format!(
            "Client {} is configured with secret but SECRET_HASH was not received",
            client.id
        )));
    };
    usernames
        .iter()
        .any(|u| secret_eq(&secret_hash(secret, u, &client.id), given))
        .then_some(())
        .ok_or_else(|| {
            not_authorized(format!(
                "Unable to verify secret hash for client {}",
                client.id
            ))
        })
}

pub fn signer(ctx: &RequestContext, pool_id: &str) -> Result<Arc<RsaSigner>> {
    mcle_identity::shared_signer(&mcle_engine_directory::signer_name(&ctx.sandbox, pool_id))
        .ok_or_else(|| CloudError::internal("could not create a signing key"))
}

/// MCLE's own base URL, unless `MCLE_EXACT_ISSUERS=1` asks for the issuer AWS would name.
pub fn issuer(ctx: &RequestContext, pool: &Pool) -> String {
    if std::env::var("MCLE_EXACT_ISSUERS").is_ok_and(|v| v == "1") {
        let region = pool.settings["_region"].as_str().unwrap_or_default();
        return format!("https://cognito-idp.{region}.amazonaws.com/{}", pool.id);
    }
    format!("{}/{}", ctx.public_base_url.trim_end_matches('/'), pool.id)
}

fn base32(bytes: &[u8]) -> String {
    let (mut acc, mut bits, mut out) = (0u32, 0, String::new());
    for b in bytes {
        acc = (acc << 8) | u32::from(*b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32[((acc >> bits) & 31) as usize] as char);
        }
    }
    out
}

fn unbase32(s: &str) -> Vec<u8> {
    let (mut acc, mut bits, mut out) = (0u32, 0, Vec::new());
    for c in s.bytes() {
        let Some(v) = BASE32.iter().position(|b| *b == c) else {
            continue;
        };
        acc = (acc << 5) | v as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// RFC 6238 with SHA-1, 30 seconds and 6 digits, as authenticator apps default to.
fn totp_at(secret: &str, step: i64) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &unbase32(secret));
    let mac = hmac::sign(&key, &step.to_be_bytes());
    let mac = mac.as_ref();
    let at = usize::from(mac[mac.len() - 1] & 0x0f);
    let n = u32::from_be_bytes([mac[at], mac[at + 1], mac[at + 2], mac[at + 3]]) & 0x7fff_ffff;
    format!("{:06}", n % 1_000_000)
}

/// The second factors a user has switched on.
pub fn enabled_factors(user: &User, extra: &Extra) -> Vec<&'static str> {
    let totp = user.mfa_enabled && user.totp.as_ref().is_some_and(|t| t.verified);
    [
        (extra.sms_mfa, "SMS_MFA"),
        (totp, "SOFTWARE_TOKEN_MFA"),
        (extra.email_mfa, "EMAIL_OTP"),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect()
}

/// The step `code` belongs to, allowing one step of clock drift and never a used one.
fn totp_step(totp: &Totp, code: &str, now: i64) -> Option<i64> {
    let current = now / TOTP_STEP;
    (current - 1..=current + 1)
        .find(|s| *s > totp.last_step && secret_eq(&totp_at(&totp.secret, *s), code))
}

#[derive(Clone, Copy)]
struct SignIn<'a> {
    pool: &'a Pool,
    client: &'a Client,
}

impl Cognito {
    /// The user an access token of this sandbox stands for, while its session lives.
    pub(crate) fn access_token_user(
        &self,
        ctx: &RequestContext,
        token: &str,
    ) -> Result<(Pool, User, Value)> {
        let bad = || not_authorized("Invalid Access Token");
        let unverified = mcle_identity::jwt_claims(token).ok_or_else(bad)?;
        let pool_id = unverified["iss"]
            .as_str()
            .and_then(|i| i.rsplit('/').next())
            .ok_or_else(bad)?;
        let pool = self.dir.pool(&ctx.sandbox, pool_id).map_err(|_| bad())?;
        let claims = signer(ctx, &pool.id)?.verify(token).ok_or_else(bad)?;
        if claims["token_use"] != "access" {
            return Err(bad());
        }
        if claims["exp"].as_i64().is_none_or(|e| e <= self.dir.now()) {
            return Err(not_authorized("Access Token has expired"));
        }
        let revoked = || not_authorized("Access Token has been revoked");
        let username = claims["username"].as_str().ok_or_else(bad)?;
        let origin = claims["origin_jti"].as_str().ok_or_else(bad)?;
        self.dir
            .grant(&ctx.sandbox, &pool.id, "origin", origin)
            .filter(|g| g.username == username)
            .ok_or_else(revoked)?;
        let user = self
            .dir
            .user(&ctx.sandbox, &pool.id, username)
            .ok()
            .filter(|u| u.enabled)
            .ok_or_else(revoked)?;
        Ok((pool, user, claims))
    }

    /// [`Cognito::access_token_user`] for the self-service operations, which need their scope.
    pub(crate) fn token_user(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<(Pool, User, Value)> {
        let found = self.access_token_user(ctx, required(body, "AccessToken")?)?;
        let scopes = found.2["scope"].as_str().unwrap_or_default();
        if !scopes.split(' ').any(|s| s == API_SCOPE) {
            return Err(not_authorized("Access Token does not have required scopes"));
        }
        Ok(found)
    }

    /// The ID and access tokens of a session, after the PreTokenGeneration trigger.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn session_tokens(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        client: &Client,
        user: &User,
        source: &str,
        (origin, auth_time): (&str, i64),
        scope: &str,
        nonce: Option<&str>,
    ) -> Result<Value> {
        let now = self.dir.now();
        let (id_ttl, access_ttl, _) = pools::lifetimes(client);
        let mut groups: Vec<_> = self
            .dir
            .groups(&ctx.sandbox, &pool.id)
            .into_iter()
            .filter(|g| user.groups.contains(&g.name))
            .collect();
        groups.sort_by_key(|g| (g.precedence.unwrap_or(i64::MAX), g.name.clone()));
        let mut names: Vec<String> = groups.iter().map(|g| g.name.clone()).collect();
        let roles: Vec<String> = groups.iter().filter_map(|g| g.role_arn.clone()).collect();
        let event_id = self.host.ids.uuid().to_string();

        let request = json!({"groupConfiguration": {
            "groupsToOverride": names,
            "iamRolesToOverride": roles,
            "preferredRole": roles.first(),
        }});
        let response = self
            .trigger(
                ctx,
                pool,
                ("PreTokenGeneration", source),
                &client.id,
                user,
                request,
            )
            .await?;
        let overrides = &response["claimsOverrideDetails"];
        if let Some(g) = overrides["groupOverrideDetails"]["groupsToOverride"].as_array() {
            names = g
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
        }

        let iss = issuer(ctx, pool);
        let common = |use_: &str, ttl: i64| {
            let mut c = json!({
                "sub": user.id,
                "iss": iss,
                "token_use": use_,
                "auth_time": auth_time,
                "iat": now,
                "exp": now + ttl,
                "jti": self.host.ids.uuid().to_string(),
                "origin_jti": origin,
                "event_id": event_id,
            });
            if !names.is_empty() {
                c["cognito:groups"] = json!(names);
            }
            c
        };

        let mut id = common("id", id_ttl);
        id["aud"] = json!(client.id);
        id["cognito:username"] = json!(user.username);
        if !roles.is_empty() {
            id["cognito:roles"] = json!(roles);
            id["cognito:preferred_role"] = json!(roles[0]);
        }
        if let Some(n) = nonce {
            id["nonce"] = json!(n);
        }
        let readable = client.settings["ReadAttributes"]
            .as_array()
            .filter(|r| !r.is_empty());
        for (k, v) in &user.attributes {
            if readable.is_some_and(|r| !r.iter().any(|x| x == k)) {
                continue;
            }
            id[k] = if k.ends_with("_verified") {
                json!(v == "true")
            } else {
                json!(v)
            };
        }
        if let Some(add) = overrides["claimsToAddOrOverride"].as_object() {
            for (k, v) in add {
                if !RESERVED.contains(&k.as_str()) {
                    id[k] = v.clone();
                }
            }
        }
        let suppress = overrides["claimsToSuppress"].as_array();
        for k in suppress.into_iter().flatten().filter_map(Value::as_str) {
            if !RESERVED.contains(&k) {
                if let Some(o) = id.as_object_mut() {
                    o.remove(k);
                }
            }
        }

        let mut access = common("access", access_ttl);
        access["client_id"] = json!(client.id);
        access["username"] = json!(user.username);
        access["scope"] = json!(scope);

        let key = signer(ctx, &pool.id)?;
        let mut out = json!({
            "AccessToken": key.sign(&access),
            "ExpiresIn": access_ttl,
            "TokenType": "Bearer",
        });
        // An OAuth sign-in without `openid` has no ID token.
        if scope == API_SCOPE || scope.split(' ').any(|s| s == "openid") {
            out["IdToken"] = json!(key.sign(&id));
        }
        Ok(out)
    }

    /// A new session: its tokens and the refresh token that renews them.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start_session(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        client: &Client,
        user: &User,
        source: &str,
        scope: &str,
        nonce: Option<&str>,
    ) -> Result<Value> {
        let now = self.dir.now();
        let (_, _, refresh_ttl) = pools::lifetimes(client);
        let origin = self
            .dir
            .issue_grant(
                &ctx.sandbox,
                &pool.id,
                "origin",
                &user.username,
                json!({"client": client.id}),
                refresh_ttl,
            )
            .map_err(cognito_error)?;
        let mut out = self
            .session_tokens(
                ctx,
                pool,
                client,
                user,
                source,
                (&origin, now),
                scope,
                nonce,
            )
            .await?;
        out["RefreshToken"] = json!(self
            .dir
            .issue_grant(
                &ctx.sandbox,
                &pool.id,
                "refresh",
                &user.username,
                json!({"client": client.id, "origin": origin, "auth_time": now, "scope": scope}),
                refresh_ttl,
            )
            .map_err(cognito_error)?);
        Ok(out)
    }

    /// The user and grant of a refresh token presented by `client`.
    pub(crate) fn refresh_grant(
        &self,
        ctx: &RequestContext,
        client: &Client,
        token: &str,
    ) -> Option<(User, mcle_engine_directory::Grant)> {
        let grant = self
            .dir
            .grant(&ctx.sandbox, &client.pool, "refresh", token)
            .filter(|g| g.data["client"] == client.id.as_str())?;
        self.dir.grant(
            &ctx.sandbox,
            &client.pool,
            "origin",
            grant.data["origin"].as_str()?,
        )?;
        let user = self
            .dir
            .user(&ctx.sandbox, &client.pool, &grant.username)
            .ok()
            .filter(|u| u.enabled)?;
        Some((user, grant))
    }

    /// `GetTokensFromRefreshToken`: the refresh flow without an auth flow name.
    pub(crate) async fn tokens_from_refresh_token(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value> {
        let (pool, client) = self.client(ctx, required(body, "ClientId")?)?;
        if client.secret.as_deref() != body["ClientSecret"].as_str() {
            return Err(not_authorized("Client authentication failed."));
        }
        let invalid_token = || not_authorized("Invalid Refresh Token");
        let (user, grant) = self
            .refresh_grant(ctx, &client, required(body, "RefreshToken")?)
            .ok_or_else(invalid_token)?;
        let text = |k: &str| grant.data[k].as_str().unwrap_or_default().to_string();
        let result = self
            .session_tokens(
                ctx,
                &pool,
                &client,
                &user,
                "TokenGeneration_RefreshTokens",
                (
                    &text("origin"),
                    grant.data["auth_time"].as_i64().unwrap_or_default(),
                ),
                &text("scope"),
                None,
            )
            .await?;
        Ok(json!({ "AuthenticationResult": result }))
    }

    async fn refresh(
        &self,
        ctx: &RequestContext,
        s: SignIn<'_>,
        token: &str,
        hash: Option<&str>,
    ) -> Result<Value> {
        let invalid_token = || not_authorized("Invalid Refresh Token");
        let (user, grant) = self
            .refresh_grant(ctx, s.client, token)
            .ok_or_else(invalid_token)?;
        check_secret_hash(s.client, &[&user.username, &user.id], hash)?;
        let text = |k: &str| grant.data[k].as_str().unwrap_or_default().to_string();
        let result = self
            .session_tokens(
                ctx,
                s.pool,
                s.client,
                &user,
                "TokenGeneration_RefreshTokens",
                (
                    &text("origin"),
                    grant.data["auth_time"].as_i64().unwrap_or_default(),
                ),
                &text("scope"),
                None,
            )
            .await?;
        Ok(json!({"AuthenticationResult": result, "ChallengeParameters": {}}))
    }

    /// A challenge the client answers with the `Session` returned here.
    fn challenge(
        &self,
        ctx: &RequestContext,
        s: &SignIn<'_>,
        user: &User,
        name: &str,
        parameters: Value,
    ) -> Result<Value> {
        let minutes = s.client.settings["AuthSessionValidity"]
            .as_i64()
            .unwrap_or(3);
        let session = self
            .dir
            .issue_grant(
                &ctx.sandbox,
                &s.pool.id,
                "challenge",
                &user.username,
                json!({"client": s.client.id, "name": name}),
                minutes * 60,
            )
            .map_err(cognito_error)?;
        Ok(json!({"ChallengeName": name, "Session": session, "ChallengeParameters": parameters}))
    }

    /// What follows a proven password: the user's state, further challenges, then tokens.
    async fn after_password(
        &self,
        ctx: &RequestContext,
        s: SignIn<'_>,
        user: User,
        new_password_done: bool,
        mfa_done: bool,
    ) -> Result<Value> {
        if !user.enabled {
            return Err(not_authorized("User is disabled."));
        }
        match user.status {
            UserStatus::Unconfirmed => {
                return Err(fail("UserNotConfirmedException", "User is not confirmed."))
            }
            UserStatus::ResetRequired => {
                return Err(fail(
                    "PasswordResetRequiredException",
                    "Password reset required for the user",
                ))
            }
            UserStatus::ForceChangePassword if !new_password_done => {
                if user.password_expires.is_some_and(|e| e <= self.dir.now()) {
                    return Err(not_authorized(
                        "Temporary password has expired and must be reset by an administrator.",
                    ));
                }
                let attributes = serde_json::to_string(&user.attributes).unwrap_or_default();
                return self.challenge(
                    ctx,
                    &s,
                    &user,
                    "NEW_PASSWORD_REQUIRED",
                    json!({"USER_ID_FOR_SRP": user.username, "requiredAttributes": "[]",
                        "userAttributes": attributes}),
                );
            }
            _ => {}
        }
        let mfa = s.pool.settings["MfaConfiguration"]
            .as_str()
            .unwrap_or("OFF");
        if !mfa_done && mfa != "OFF" {
            let extra = self.extra(ctx, s.pool, &user);
            let mut factors = enabled_factors(&user, &extra);
            // A required second factor includes an enrolled authenticator not marked enabled.
            if factors.is_empty() && mfa == "ON" && user.totp.as_ref().is_some_and(|t| t.verified) {
                factors.push("SOFTWARE_TOKEN_MFA");
            }
            let preferred = extra.preferred_mfa.as_deref();
            let chosen = factors
                .iter()
                .find(|f| preferred == Some(**f))
                .or_else(|| factors.first().filter(|_| factors.len() == 1));
            if let Some(factor) = chosen {
                return self.factor_challenge(ctx, &s, &user, factor).await;
            }
            if !factors.is_empty() {
                return self.challenge(
                    ctx,
                    &s,
                    &user,
                    "SELECT_MFA_TYPE",
                    json!({"USER_ID_FOR_SRP": user.username,
                        "MFAS_CAN_CHOOSE": json!(factors).to_string()}),
                );
            }
            if mfa == "ON" {
                return self.challenge(
                    ctx,
                    &s,
                    &user,
                    "MFA_SETUP",
                    json!({"USER_ID_FOR_SRP": user.username,
                        "MFAS_CAN_SETUP": "[\"SOFTWARE_TOKEN_MFA\"]"}),
                );
            }
        }
        let source = ("PostAuthentication", "PostAuthentication_Authentication");
        self.trigger(ctx, s.pool, source, &s.client.id, &user, json!({}))
            .await?;
        let token_source = if new_password_done {
            "TokenGeneration_NewPasswordChallenge"
        } else {
            "TokenGeneration_Authentication"
        };
        let mut result = self
            .start_session(ctx, s.pool, s.client, &user, token_source, API_SCOPE, None)
            .await?;
        self.new_device(ctx, s.pool, &user, &mut result)?;
        Ok(json!({"AuthenticationResult": result, "ChallengeParameters": {}}))
    }

    /// Asks for one factor, sending its code.
    async fn factor_challenge(
        &self,
        ctx: &RequestContext,
        s: &SignIn<'_>,
        user: &User,
        factor: &str,
    ) -> Result<Value> {
        let attribute = match factor {
            "SMS_MFA" => "phone_number",
            "EMAIL_OTP" => "email",
            _ => {
                let parameters = json!({"USER_ID_FOR_SRP": user.username});
                return self.challenge(ctx, s, user, factor, parameters);
            }
        };
        let to = user
            .attributes
            .get(attribute)
            .ok_or_else(|| invalid(format!("User has no {attribute}")))?;
        let delivery = self
            .send_code(
                ctx,
                s.pool,
                &s.client.id,
                user,
                (attribute, to),
                ("mfa", "CustomMessage_Authentication", 180),
            )
            .await?;
        let parameters = json!({
            "USER_ID_FOR_SRP": user.username,
            "CODE_DELIVERY_DELIVERY_MEDIUM": delivery["DeliveryMedium"],
            "CODE_DELIVERY_DESTINATION": delivery["Destination"],
        });
        self.challenge(ctx, s, user, factor, parameters)
    }

    /// The pool's next custom challenge, or what its Lambda decided instead.
    async fn custom_step(
        &self,
        ctx: &RequestContext,
        s: SignIn<'_>,
        user: User,
        history: Vec<Value>,
    ) -> Result<Value> {
        let lambda = |name: &'static str| -> Result<()> {
            match s.pool.settings["LambdaConfig"][name].is_string() {
                true => Ok(()),
                false => Err(invalid(format!(
                    "Custom auth lambda trigger is not configured for the user pool: {name}"
                ))),
            }
        };
        lambda("DefineAuthChallenge")?;
        let request = json!({"session": history, "userNotFound": false});
        let source = ("DefineAuthChallenge", "DefineAuthChallenge_Authentication");
        let define = self
            .trigger(ctx, s.pool, source, &s.client.id, &user, request)
            .await?;
        if define["failAuthentication"] == true {
            return Err(bad_credentials());
        }
        if define["issueTokens"] == true {
            return self.after_password(ctx, s, user, false, true).await;
        }
        let name = define["challengeName"].as_str().unwrap_or_default();
        if name != "CUSTOM_CHALLENGE" {
            return Err(invalid(format!(
                "MCLE supports only CUSTOM_CHALLENGE in custom authentication, not {name}"
            )));
        }
        if history.len() >= 20 {
            return Err(bad_credentials());
        }
        lambda("CreateAuthChallenge")?;
        let request = json!({"session": history, "challengeName": name});
        let source = ("CreateAuthChallenge", "CreateAuthChallenge_Authentication");
        let made = self
            .trigger(ctx, s.pool, source, &s.client.id, &user, request)
            .await?;
        let minutes = s.client.settings["AuthSessionValidity"]
            .as_i64()
            .unwrap_or(3);
        let session = self
            .dir
            .issue_grant(
                &ctx.sandbox,
                &s.pool.id,
                "challenge",
                &user.username,
                json!({"client": s.client.id, "name": name, "history": history,
                    "private": made["privateChallengeParameters"],
                    "metadata": made["challengeMetadata"]}),
                minutes * 60,
            )
            .map_err(cognito_error)?;
        let mut parameters = match &made["publicChallengeParameters"] {
            Value::Object(o) => Value::Object(o.clone()),
            _ => json!({}),
        };
        parameters["USERNAME"] = json!(user.username);
        Ok(json!({"ChallengeName": name, "Session": session, "ChallengeParameters": parameters}))
    }

    async fn custom_answer(
        &self,
        ctx: &RequestContext,
        s: SignIn<'_>,
        user: User,
        data: &Value,
        answer: &str,
    ) -> Result<Value> {
        if !s.pool.settings["LambdaConfig"]["VerifyAuthChallengeResponse"].is_string() {
            return Err(invalid(
                "Custom auth lambda trigger is not configured for the user pool: \
                 VerifyAuthChallengeResponse",
            ));
        }
        let request = json!({"privateChallengeParameters": data["private"],
            "challengeAnswer": answer, "userNotFound": false});
        let source = (
            "VerifyAuthChallengeResponse",
            "VerifyAuthChallengeResponse_Authentication",
        );
        let verdict = self
            .trigger(ctx, s.pool, source, &s.client.id, &user, request)
            .await?;
        let mut history = data["history"].as_array().cloned().unwrap_or_default();
        let mut entry = json!({"challengeName": "CUSTOM_CHALLENGE",
            "challengeResult": verdict["answerCorrect"] == true});
        if !data["metadata"].is_null() {
            entry["challengeMetadata"] = data["metadata"].clone();
        }
        history.push(entry);
        self.custom_step(ctx, s, user, history).await
    }

    async fn pre_authentication(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        client: &Client,
        user: &User,
    ) -> Result<()> {
        let source = ("PreAuthentication", "PreAuthentication_Authentication");
        self.trigger(ctx, pool, source, &client.id, user, json!({}))
            .await?;
        Ok(())
    }

    /// Checks a username and password as the password flows and the sign-in page do.
    pub(crate) async fn password_sign_in(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        client: &Client,
        username: &str,
        password: &str,
    ) -> Result<User> {
        let Some(user) = self.find_user(ctx, pool, username) else {
            return Err(if users::hides_users(client) {
                bad_credentials()
            } else {
                no_such_user()
            });
        };
        self.pre_authentication(ctx, pool, client, &user).await?;
        if !user.password.as_ref().is_some_and(|h| h.verify(password)) {
            return Err(bad_credentials());
        }
        Ok(user)
    }

    /// The first step of `USER_SRP_AUTH`. A client that hides users gets a plausible answer
    /// for an unknown one, which then fails like a wrong password.
    async fn srp_start(
        &self,
        ctx: &RequestContext,
        s: SignIn<'_>,
        username: &str,
        client_public: &str,
    ) -> Result<Value> {
        let user = self.find_user(ctx, s.pool, username);
        let (name, verifier) = match &user {
            Some(u) => {
                self.pre_authentication(ctx, s.pool, s.client, u).await?;
                (u.username.clone(), u.srp.clone())
            }
            None if users::hides_users(s.client) => (username.to_string(), None),
            None => return Err(no_such_user()),
        };
        let verifier = match verifier {
            Some(v) => v,
            None => {
                // The salt of an unknown user must be the same every time, or it tells.
                let key = signer(ctx, &s.pool.id)?.jwk()["n"].to_string();
                let fake = digest::digest(&digest::SHA256, format!("{key}{name}").as_bytes());
                mcle_engine_directory::SrpVerifier {
                    salt: srp::hex(&fake.as_ref()[..16]),
                    verifier: srp::hex(fake.as_ref()),
                }
            }
        };
        let challenge =
            srp::challenge(&verifier, client_public).ok_or_else(|| invalid("Invalid SRP_A"))?;
        let block = self
            .dir
            .issue_grant(
                &ctx.sandbox,
                &s.pool.id,
                "srp",
                &name,
                json!({"client": s.client.id, "shared": challenge.shared,
                    "scramble": challenge.scramble, "known": user.is_some()}),
                180,
            )
            .map_err(cognito_error)?;
        Ok(json!({
            "ChallengeName": "PASSWORD_VERIFIER",
            "ChallengeParameters": {
                "SALT": verifier.salt,
                "SRP_B": challenge.public,
                "SECRET_BLOCK": STANDARD.encode(block),
                "USERNAME": name,
                "USER_ID_FOR_SRP": name,
            },
        }))
    }

    pub(crate) async fn initiate_auth(
        &self,
        ctx: &RequestContext,
        body: &Value,
        admin: bool,
    ) -> Result<Value> {
        let (pool, client) = if admin {
            self.pool_client(ctx, body)?
        } else {
            self.client(ctx, required(body, "ClientId")?)?
        };
        let flow = required(body, "AuthFlow")?;
        let p = &body["AuthParameters"];
        let allowed = pools::auth_flows(&client);
        let enabled = |names: &[&str]| {
            if allowed.iter().any(|f| names.contains(f)) {
                Ok(())
            } else {
                Err(invalid(format!("{flow} flow not enabled for this client")))
            }
        };
        let s = SignIn {
            pool: &pool,
            client: &client,
        };
        match flow {
            "USER_PASSWORD_AUTH" | "ADMIN_USER_PASSWORD_AUTH" | "ADMIN_NO_SRP_AUTH" => {
                if flow != "USER_PASSWORD_AUTH" && !admin {
                    return Err(invalid("Initiate Auth method not supported"));
                }
                if admin {
                    enabled(&["ALLOW_ADMIN_USER_PASSWORD_AUTH", "ADMIN_NO_SRP_AUTH"])?;
                } else {
                    enabled(&["ALLOW_USER_PASSWORD_AUTH", "USER_PASSWORD_AUTH"])?;
                }
                let username = required(p, "USERNAME")?;
                check_secret_hash(&client, &[username], p["SECRET_HASH"].as_str())?;
                let password = required(p, "PASSWORD")?;
                let user = self
                    .password_sign_in(ctx, &pool, &client, username, password)
                    .await?;
                self.after_password(ctx, s, user, false, false).await
            }
            "USER_SRP_AUTH" => {
                enabled(&["ALLOW_USER_SRP_AUTH"])?;
                let username = required(p, "USERNAME")?;
                check_secret_hash(&client, &[username], p["SECRET_HASH"].as_str())?;
                self.srp_start(ctx, s, username, required(p, "SRP_A")?)
                    .await
            }
            "CUSTOM_AUTH" => {
                enabled(&["ALLOW_CUSTOM_AUTH", "CUSTOM_AUTH_FLOW_ONLY"])?;
                let username = required(p, "USERNAME")?;
                check_secret_hash(&client, &[username], p["SECRET_HASH"].as_str())?;
                if !p["CHALLENGE_NAME"].is_null() {
                    return Err(invalid(
                        "MCLE does not support SRP inside custom authentication",
                    ));
                }
                let user = self.find_user(ctx, &pool, username).ok_or_else(|| {
                    if users::hides_users(&client) {
                        bad_credentials()
                    } else {
                        no_such_user()
                    }
                })?;
                self.pre_authentication(ctx, &pool, &client, &user).await?;
                self.custom_step(ctx, s, user, Vec::new()).await
            }
            "REFRESH_TOKEN_AUTH" | "REFRESH_TOKEN" => {
                // Clients created without a list of flows may always refresh.
                if client.settings["ExplicitAuthFlows"]
                    .as_array()
                    .is_some_and(|a| {
                        a.iter()
                            .any(|f| f.as_str().is_some_and(|f| f.starts_with("ALLOW_")))
                    })
                {
                    enabled(&["ALLOW_REFRESH_TOKEN_AUTH"])?;
                }
                self.refresh(
                    ctx,
                    s,
                    required(p, "REFRESH_TOKEN")?,
                    p["SECRET_HASH"].as_str(),
                )
                .await
            }
            _ => Err(invalid(format!("MCLE does not support the {flow} flow"))),
        }
    }

    pub(crate) async fn respond(
        &self,
        ctx: &RequestContext,
        body: &Value,
        admin: bool,
    ) -> Result<Value> {
        let (pool, client) = if admin {
            self.pool_client(ctx, body)?
        } else {
            self.client(ctx, required(body, "ClientId")?)?
        };
        let name = required(body, "ChallengeName")?;
        let r = &body["ChallengeResponses"];
        let username = required(r, "USERNAME")?;
        check_secret_hash(&client, &[username], r["SECRET_HASH"].as_str())?;
        let expired = || not_authorized("Invalid session for the user.");
        let s = SignIn {
            pool: &pool,
            client: &client,
        };

        if name == "PASSWORD_VERIFIER" {
            let block = required(r, "PASSWORD_CLAIM_SECRET_BLOCK")?;
            let token = STANDARD
                .decode(block)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .ok_or_else(bad_credentials)?;
            let grant = self
                .dir
                .take_grant(&ctx.sandbox, &pool.id, "srp", &token)
                .filter(|g| g.data["client"] == client.id.as_str() && g.username == username)
                .ok_or_else(bad_credentials)?;
            let expected = srp::signature(
                grant.data["shared"].as_str().unwrap_or_default(),
                grant.data["scramble"].as_str().unwrap_or_default(),
                pool_name(&pool.id),
                &grant.username,
                token.as_bytes(),
                required(r, "TIMESTAMP")?,
            )
            .ok_or_else(bad_credentials)?;
            let given = required(r, "PASSWORD_CLAIM_SIGNATURE")?;
            if grant.data["known"] != true || !secret_eq(&expected, given) {
                return Err(bad_credentials());
            }
            let user = self
                .dir
                .user(&ctx.sandbox, &pool.id, &grant.username)
                .map_err(|_| bad_credentials())?;
            return self.after_password(ctx, s, user, false, false).await;
        }

        let session = required(body, "Session")?;
        let grant = self
            .dir
            .take_grant(&ctx.sandbox, &pool.id, "challenge", session)
            .filter(|g| g.data["client"] == client.id.as_str() && g.data["name"] == name)
            .ok_or_else(expired)?;
        let mut user = self
            .find_user(ctx, &pool, username)
            .filter(|u| u.username == grant.username)
            .ok_or_else(expired)?;
        match name {
            "NEW_PASSWORD_REQUIRED" => {
                let password = required(r, "NEW_PASSWORD")?;
                let extra: Vec<Value> = r
                    .as_object()
                    .unwrap_or(&Map::new())
                    .iter()
                    .filter_map(|(k, v)| {
                        Some(json!({"Name": k.strip_prefix("userAttributes.")?, "Value": v}))
                    })
                    .collect();
                let new = users::attributes(&pool, Some(&client), &json!(extra), false)?;
                pool.policy.check(password).map_err(cognito_error)?;
                user.attributes.extend(new);
                self.set_password(&pool, &mut user, password)?;
                user.status = UserStatus::Confirmed;
                self.save(ctx, &pool, &user)?;
                self.after_password(ctx, s, user, true, false).await
            }
            "SOFTWARE_TOKEN_MFA" => {
                let code = required(r, "SOFTWARE_TOKEN_MFA_CODE")?;
                let now = self.dir.now();
                let totp = user
                    .totp
                    .as_mut()
                    .filter(|t| t.verified)
                    .ok_or_else(expired)?;
                totp.last_step = totp_step(totp, code, now).ok_or_else(|| {
                    fail("CodeMismatchException", "Invalid code received for user")
                })?;
                self.save(ctx, &pool, &user)?;
                self.after_password(ctx, s, user, false, true).await
            }
            "SMS_MFA" | "EMAIL_OTP" => {
                let key = if name == "SMS_MFA" {
                    "SMS_MFA_CODE"
                } else {
                    "EMAIL_OTP_CODE"
                };
                self.dir
                    .redeem_code(
                        &ctx.sandbox,
                        &pool.id,
                        &user.username,
                        "mfa",
                        required(r, key)?,
                    )
                    .map_err(cognito_error)?;
                self.after_password(ctx, s, user, false, true).await
            }
            "SELECT_MFA_TYPE" => {
                let answer = required(r, "ANSWER")?;
                let extra = self.extra(ctx, &pool, &user);
                if !enabled_factors(&user, &extra).contains(&answer) {
                    return Err(invalid("Invalid MFA type"));
                }
                self.factor_challenge(ctx, &s, &user, answer).await
            }
            "CUSTOM_CHALLENGE" => {
                let answer = required(r, "ANSWER")?;
                self.custom_answer(ctx, s, user, &grant.data, answer).await
            }
            "MFA_SETUP" => {
                if !user.totp.as_ref().is_some_and(|t| t.verified) {
                    return Err(expired());
                }
                self.after_password(ctx, s, user, false, true).await
            }
            _ => Err(invalid(format!(
                "MCLE does not support the {name} challenge"
            ))),
        }
    }

    pub(crate) fn revoke_token(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, client) = self.client(ctx, required(body, "ClientId")?)?;
        match (&client.secret, body["ClientSecret"].as_str()) {
            (Some(s), Some(given)) if secret_eq(s, given) => {}
            (None, _) => {}
            _ => return Err(not_authorized("Invalid client secret")),
        }
        if client.settings["EnableTokenRevocation"] == false {
            return Err(fail(
                "UnsupportedOperationException",
                "Token revocation is disabled for this client",
            ));
        }
        let token = required(body, "Token")?;
        // An unknown token is already revoked; another client's is left alone.
        if let Some((_, grant)) = self.refresh_grant(ctx, &client, token) {
            if let Some(origin) = grant.data["origin"].as_str() {
                self.dir
                    .revoke_grant(&ctx.sandbox, &pool.id, "origin", origin);
            }
            self.dir
                .revoke_grant(&ctx.sandbox, &pool.id, "refresh", token);
        }
        Ok(json!({}))
    }

    /// The user enrolling TOTP, named by an access token or an `MFA_SETUP` session.
    fn enrolling(&self, ctx: &RequestContext, body: &Value) -> Result<(Pool, User, Option<Value>)> {
        if body["AccessToken"].is_string() {
            let (pool, user, _) = self.token_user(ctx, body)?;
            return Ok((pool, user, None));
        }
        let session = required(body, "Session")?;
        self.dir
            .pools(&ctx.sandbox)
            .into_iter()
            .find_map(|pool| {
                let grant = self
                    .dir
                    .take_grant(&ctx.sandbox, &pool.id, "challenge", session)
                    .filter(|g| g.data["name"] == "MFA_SETUP")?;
                let user = self
                    .dir
                    .user(&ctx.sandbox, &pool.id, &grant.username)
                    .ok()?;
                Some((pool, user, Some(grant.data)))
            })
            .ok_or_else(|| not_authorized("Invalid session for the user."))
    }

    /// A new session for the next step of an enrolment started with one.
    fn next_setup_session(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        user: &User,
        data: Value,
    ) -> Result<String> {
        self.dir
            .issue_grant(
                &ctx.sandbox,
                &pool.id,
                "challenge",
                &user.username,
                data,
                180,
            )
            .map_err(cognito_error)
    }

    pub(crate) fn associate_totp(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, mut user, setup) = self.enrolling(ctx, body)?;
        let mut key = [0u8; 20];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| CloudError::internal("system RNG failed"))?;
        let secret = base32(&key);
        // The working authenticator stays in force until a code confirms the new one.
        user.totp_pending = Some(secret.clone());
        self.save(ctx, &pool, &user)?;
        let mut out = json!({ "SecretCode": secret });
        if let Some(data) = setup {
            out["Session"] = json!(self.next_setup_session(ctx, &pool, &user, data)?);
        }
        Ok(out)
    }

    pub(crate) fn verify_totp(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, mut user, setup) = self.enrolling(ctx, body)?;
        let code = required(body, "UserCode")?;
        let now = self.dir.now();
        let secret = user
            .totp_pending
            .take()
            .ok_or_else(|| invalid("Associate a software token first"))?;
        let mut totp = Totp {
            secret,
            verified: true,
            last_step: 0,
        };
        totp.last_step = totp_step(&totp, code, now)
            .ok_or_else(|| fail("EnableSoftwareTokenMFAException", "Code mismatch"))?;
        user.totp = Some(totp);
        self.save(ctx, &pool, &user)?;
        let mut out = json!({"Status": "SUCCESS"});
        if let Some(data) = setup {
            out["Session"] = json!(self.next_setup_session(ctx, &pool, &user, data)?);
        }
        Ok(out)
    }

    fn set_preference(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        mut user: User,
        body: &Value,
    ) -> Result<Value> {
        let mut extra = self.extra(ctx, pool, &user);
        let mut preferred = Vec::new();
        for (key, name) in [
            ("SMSMfaSettings", "SMS_MFA"),
            ("SoftwareTokenMfaSettings", "SOFTWARE_TOKEN_MFA"),
            ("EmailMfaSettings", "EMAIL_OTP"),
        ] {
            let settings = &body[key];
            if settings.is_null() {
                continue;
            }
            let enabled = settings["Enabled"] == true;
            if enabled {
                let has = |a: &str| user.attributes.contains_key(a);
                if name == "SMS_MFA" && !has("phone_number") || name == "EMAIL_OTP" && !has("email")
                {
                    return Err(invalid(
                        "User does not have delivery config set to turn on this MFA",
                    ));
                }
                if name == "SOFTWARE_TOKEN_MFA" && !user.totp.as_ref().is_some_and(|t| t.verified) {
                    return Err(invalid("User has not verified software token mfa"));
                }
            }
            match name {
                "SMS_MFA" => extra.sms_mfa = enabled,
                "EMAIL_OTP" => extra.email_mfa = enabled,
                _ => user.mfa_enabled = enabled,
            }
            if enabled && settings["PreferredMfa"] == true {
                preferred.push(name);
            } else if extra.preferred_mfa.as_deref() == Some(name) {
                extra.preferred_mfa = None;
            }
        }
        match preferred[..] {
            [] => {}
            [one] => extra.preferred_mfa = Some(one.to_string()),
            _ => return Err(invalid("Only one factor can be preferred")),
        }
        self.save(ctx, pool, &user)?;
        self.save_extra(ctx, pool, &user, &extra)?;
        Ok(json!({}))
    }

    pub(crate) fn mfa_preference(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, user, _) = self.token_user(ctx, body)?;
        self.set_preference(ctx, &pool, user, body)
    }

    pub(crate) fn admin_mfa_preference(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, user) = self.admin_user(ctx, body)?;
        self.set_preference(ctx, &pool, user, body)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn totp_matches_rfc_6238_and_works_once() {
        // The RFC's SHA-1 key "12345678901234567890" at T = 59.
        let secret = base32(b"12345678901234567890");
        assert_eq!(unbase32(&secret), b"12345678901234567890");
        assert_eq!(totp_at(&secret, 1), "287082");
        let mut t = Totp {
            secret,
            verified: true,
            last_step: 0,
        };
        assert_eq!(totp_step(&t, "287082", 59), Some(1));
        t.last_step = 1;
        assert_eq!(totp_step(&t, "287082", 59), None);
    }
}
