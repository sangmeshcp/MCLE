//! Registered applications (written through Microsoft Graph), which are held to their
//! registration: secret, redirect URI and grant. Also the user sign-in flows, which only a
//! registered application has: authorization code with PKCE, device code, and `userinfo`.

use crate::{oauth_error, Entra};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use bytes::Bytes;
use mcle_cloud_azure::{apps, tokens};
use mcle_engine_directory::{secret_eq, Client, Grant, PasswordHash, User};
use mcle_sdk::{Body, OpInput, OpOutput, RequestContext, SandboxId, Store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const CODE_SECS: i64 = 600;
const DEVICE_SECS: i64 = 900;
const REFRESH_SECS: i64 = 90 * 24 * 3600;
const DEVICES: &str = "entra-devicecodes";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const OIDC_SCOPES: &[&str] = &["openid", "profile", "email", "offline_access"];
/// The parameters of an authorization request, carried through the sign-in form.
const CARRIED: &[&str] = &[
    "client_id",
    "response_type",
    "redirect_uri",
    "response_mode",
    "scope",
    "state",
    "nonce",
    "code_challenge",
    "code_challenge_method",
];

#[derive(Clone, Serialize, Deserialize)]
struct Device {
    client_id: String,
    scope: String,
    expires: i64,
    user: Option<String>,
}

fn invalid_grant(code: u32, description: &str) -> OpOutput {
    oauth_error(400, "invalid_grant", code, description)
}

pub(crate) fn unknown_client(client_id: &str) -> OpOutput {
    oauth_error(
        400,
        "unauthorized_client",
        700_016,
        &format!("Application with identifier '{client_id}' was not found in the directory."),
    )
}

fn param<'a>(input: &'a OpInput, key: &str) -> Option<&'a str> {
    input.body_str(key).or_else(|| input.query(key))
}

/// `client_secret_basic`.
fn basic(input: &OpInput) -> Option<(String, String)> {
    let encoded = input.header("authorization")?.strip_prefix("Basic ")?;
    let text = String::from_utf8(STANDARD.decode(encoded).ok()?).ok()?;
    let (id, secret) = text.split_once(':')?;
    let decode = |s: &str| {
        mcle_sdk::util::parse_query(&format!("v={s}"))
            .pop()
            .map_or_else(String::new, |p| p.1)
    };
    Some((decode(id), decode(secret)))
}

pub(crate) fn client_id(input: &OpInput) -> Option<String> {
    input
        .body_str("client_id")
        .map(str::to_string)
        .or_else(|| basic(input).map(|b| b.0))
}

/// The redirect lists of a registration that hold `uri`: confidential (`web`) or public.
fn redirect_kind(app: &Client, uri: &str) -> Option<bool> {
    let holds = |platform: &str| {
        app.settings[platform]["redirectUris"]
            .as_array()
            .is_some_and(|l| l.iter().any(|u| u == uri))
    };
    if holds("web") {
        Some(true)
    } else {
        (holds("spa") || holds("publicClient")).then_some(false)
    }
}

fn pkce_matches(challenge: &str, verifier: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && secret_eq(
            challenge,
            &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        )
}

fn percent(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn page(status: u16, body: &str) -> OpOutput {
    OpOutput {
        status,
        headers: vec![
            ("cache-control".into(), "no-store".into()),
            ("x-frame-options".into(), "DENY".into()),
            (
                "content-security-policy".into(),
                "default-src 'none'; frame-ancestors 'none'".into(),
            ),
        ],
        body: Body::Bytes {
            content_type: "text/html; charset=utf-8".into(),
            data: Bytes::from(format!("<!doctype html><title>Sign in</title><body>{body}")),
        },
    }
}

fn credentials_form(action: &str, hidden: &str, message: &str) -> String {
    format!(
        "<p>{}</p><form method=\"post\" action=\"{}\">{hidden}\
         <input name=\"username\" autocomplete=\"username\">\
         <input name=\"password\" type=\"password\">\
         <button>Sign in</button></form>",
        escape(message),
        escape(action)
    )
}

/// The resource and delegated scopes a user sign-in asks for. Only what MCLE can stand behind:
/// the OIDC scopes, Graph's `User.Read`, and `<app>/.default` of a registered application.
struct Scopes {
    resource: String,
    scp: Vec<String>,
}

impl Entra {
    fn scopes(&self, sb: &SandboxId, tenant: &str, scope: &str) -> Option<Scopes> {
        let mut resource: Option<String> = None;
        let mut scp = Vec::new();
        for s in scope.split_whitespace() {
            let (target, name) = if OIDC_SCOPES.contains(&s) {
                scp.push(s.to_string());
                continue;
            } else if s == "User.Read" || s == "https://graph.microsoft.com/User.Read" {
                ("https://graph.microsoft.com".to_string(), "User.Read")
            } else {
                let target = s.strip_suffix("/.default")?;
                apps::resource_application(&self.host, sb, tenant, target)?;
                (target.to_string(), "user_impersonation")
            };
            if resource.as_ref().is_some_and(|r| *r != target) {
                return None;
            }
            resource = Some(target);
            scp.push(name.to_string());
        }
        if scp.is_empty() {
            return None;
        }
        Some(Scopes {
            resource: resource.unwrap_or_else(|| "https://graph.microsoft.com".into()),
            scp,
        })
    }

    fn check_secret(&self, app: &Client, secret: &str) -> Result<(), OpOutput> {
        let now = self.host.clock.now().unix_timestamp();
        let mut expired = false;
        for s in app.settings["_secrets"].as_array().into_iter().flatten() {
            let hash: Option<PasswordHash> = serde_json::from_value(s["hash"].clone()).ok();
            if hash.is_some_and(|h| h.verify(secret)) {
                if s["start"].as_i64().is_some_and(|t| t <= now)
                    && s["end"].as_i64().is_some_and(|t| now < t)
                {
                    return Ok(());
                }
                expired = true;
            }
        }
        Err(if expired {
            oauth_error(
                401,
                "invalid_client",
                7_000_222,
                "The provided client secret keys are expired or not yet valid.",
            )
        } else {
            oauth_error(
                401,
                "invalid_client",
                7_000_215,
                "Invalid client secret provided. Ensure the secret being sent in the request is the client secret value.",
            )
        })
    }

    /// A confidential client proves itself; a public one must not send a secret.
    fn authenticate(
        &self,
        app: &Client,
        input: &OpInput,
        confidential: bool,
    ) -> Result<(), OpOutput> {
        let secret = input
            .body_str("client_secret")
            .map(str::to_string)
            .or_else(|| basic(input).map(|b| b.1));
        if input.body_str("client_assertion").is_some() {
            return Err(oauth_error(
                401,
                "invalid_client",
                700_213,
                "No matching federated identity record found for presented assertion.",
            ));
        }
        match (confidential, secret) {
            (true, Some(s)) => self.check_secret(app, &s),
            (true, None) => Err(oauth_error(
                401,
                "invalid_client",
                7_000_218,
                "The request body must contain the following parameter: 'client_secret'.",
            )),
            (false, None) => Ok(()),
            (false, Some(_)) => Err(oauth_error(
                401,
                "invalid_client",
                700_025,
                "Client is public so neither 'client_assertion' nor 'client_secret' should be presented.",
            )),
        }
    }

    /// The registration a token request is made for, in the tenant it names.
    pub(crate) fn registered_tenant(
        app: &Client,
        raw_tenant: &str,
        client_id: &str,
    ) -> Result<String, OpOutput> {
        let own = app.pool.trim_start_matches("entra:").to_string();
        if matches!(raw_tenant, "common" | "organizations") || raw_tenant == own {
            Ok(own)
        } else {
            Err(unknown_client(client_id))
        }
    }

    fn user_claims(user: &User) -> serde_json::Map<String, Value> {
        let mut out = serde_json::Map::new();
        for (claim, attribute) in [
            ("preferred_username", "userPrincipalName"),
            ("upn", "userPrincipalName"),
            ("name", "displayName"),
            ("email", "mail"),
        ] {
            if let Some(v) = user.attributes.get(attribute) {
                out.insert(claim.into(), json!(v));
            }
        }
        out
    }

    /// Access, ID and refresh tokens for a signed-in user.
    #[allow(clippy::too_many_arguments)]
    fn user_tokens(
        &self,
        ctx: &RequestContext,
        authority: &str,
        app: &Client,
        user: &User,
        scope: &str,
        nonce: Option<&str>,
        confidential: bool,
    ) -> Result<OpOutput, OpOutput> {
        let tenant = app.pool.trim_start_matches("entra:");
        let scopes = self
            .scopes(&ctx.sandbox, tenant, scope)
            .ok_or_else(|| invalid_scope(scope))?;
        let now = self.host.clock.now().unix_timestamp();
        let mut extra = serde_json::Map::new();
        extra.insert("oid".into(), json!(user.id));
        extra.insert("sub".into(), json!(user.id));
        extra.insert("idtyp".into(), json!("user"));
        extra.insert("scp".into(), json!(scopes.scp.join(" ")));
        extra.extend(Self::user_claims(user));
        let (access, _) = tokens::access_token(
            &self.host,
            tenant,
            &app.id,
            &scopes.resource,
            Value::Object(extra),
        );
        let mut out = json!({
            "token_type": "Bearer",
            "scope": scopes.scp.join(" "),
            "expires_in": tokens::LIFETIME_SECS,
            "ext_expires_in": tokens::LIFETIME_SECS,
            "access_token": access,
            "client_info": URL_SAFE_NO_PAD.encode(json!({"uid": user.id, "utid": tenant}).to_string()),
        });
        let asked = |s: &str| scope.split_whitespace().any(|x| x == s);
        if asked("openid") {
            let mut claims = Self::user_claims(user);
            for (k, v) in [
                ("aud", json!(app.id)),
                ("iss", json!(format!("{authority}/{tenant}/v2.0"))),
                ("iat", json!(now)),
                ("nbf", json!(now)),
                ("exp", json!(now + tokens::LIFETIME_SECS)),
                ("oid", json!(user.id)),
                ("sub", json!(user.id)),
                ("tid", json!(tenant)),
                ("ver", json!("2.0")),
            ] {
                claims.insert(k.into(), v);
            }
            if let Some(n) = nonce {
                claims.insert("nonce".into(), json!(n));
            }
            out["id_token"] = json!(tokens::sign(&Value::Object(claims)));
        }
        if asked("offline_access") {
            let refresh = self
                .dir
                .issue_grant(
                    &ctx.sandbox,
                    &app.pool,
                    "refresh",
                    &user.username,
                    json!({"client": app.id, "scope": scope, "confidential": confidential}),
                    REFRESH_SECS,
                )
                .map_err(|_| internal())?;
            out["refresh_token"] = json!(refresh);
        }
        Ok(OpOutput::json(out))
    }

    fn live_user(&self, sb: &SandboxId, pool: &str, username: &str) -> Result<User, OpOutput> {
        self.dir
            .user(sb, pool, username)
            .ok()
            .filter(|u| u.enabled)
            .ok_or_else(|| invalid_grant(50_057, "The user account is disabled or deleted."))
    }

    /// A token request of a registered application.
    pub(crate) fn registered_grant(
        &self,
        ctx: &RequestContext,
        authority: &str,
        app: &Client,
        input: &OpInput,
        v2: bool,
    ) -> Result<OpOutput, OpOutput> {
        let tenant = Self::registered_tenant(app, input.param("tenant").unwrap_or(""), &app.id)?;
        let disabled = apps::principals(&self.host)
            .get(&ctx.sandbox, &tokens::object_id(&app.id))
            .is_some_and(|p| !p.account_enabled);
        if disabled {
            return Err(oauth_error(
                400,
                "unauthorized_client",
                7_000_112,
                "Application is disabled.",
            ));
        }
        let grant_type = input.body_str("grant_type").unwrap_or("");
        if grant_type == "client_credentials" {
            self.authenticate(app, input, true)?;
            let resource = if v2 {
                input
                    .body_str("scope")
                    .and_then(|s| s.strip_suffix("/.default"))
                    .ok_or_else(|| {
                        oauth_error(
                            400,
                            "invalid_scope",
                            1_002_012,
                            "The provided value for the input parameter 'scope' is not valid: it must end in /.default.",
                        )
                    })?
                    .to_string()
            } else {
                input
                    .body_str("resource")
                    .unwrap_or("https://management.core.windows.net/")
                    .to_string()
            };
            let mut extra = json!({});
            let roles = apps::roles(&self.host, &ctx.sandbox, &tenant, &app.id, &resource);
            if !roles.is_empty() {
                extra["roles"] = json!(roles);
            }
            let (token, expires) =
                tokens::access_token(&self.host, &tenant, &app.id, &resource, extra);
            return Ok(OpOutput::json(if v2 {
                json!({"token_type": "Bearer", "expires_in": tokens::LIFETIME_SECS,
                    "ext_expires_in": tokens::LIFETIME_SECS, "access_token": token})
            } else {
                json!({"token_type": "Bearer", "expires_in": tokens::LIFETIME_SECS.to_string(),
                    "expires_on": expires.to_string(), "resource": resource, "access_token": token})
            }));
        }
        let delegated = [
            "authorization_code",
            "refresh_token",
            DEVICE_GRANT,
            "device_code",
        ];
        if !v2 || !delegated.contains(&grant_type) {
            return Err(oauth_error(
                400,
                "unsupported_grant_type",
                70_003,
                &format!("The app requested an unsupported grant type '{grant_type}'."),
            ));
        }
        match grant_type {
            "authorization_code" => self.code_grant(ctx, authority, app, input),
            "refresh_token" => {
                let token = input.body_str("refresh_token").unwrap_or("");
                let grant = self
                    .dir
                    .grant(&ctx.sandbox, &app.pool, "refresh", token)
                    .filter(|g| g.data["client"] == app.id.as_str())
                    .ok_or_else(|| {
                        invalid_grant(70_000, "The refresh token is invalid or expired.")
                    })?;
                let confidential = grant.data["confidential"] == true;
                self.authenticate(app, input, confidential)?;
                let user = self.live_user(&ctx.sandbox, &app.pool, &grant.username)?;
                let granted = grant.data["scope"].as_str().unwrap_or("");
                let asked = input.body_str("scope").unwrap_or(granted);
                if !asked
                    .split_whitespace()
                    .all(|s| OIDC_SCOPES.contains(&s) || granted.split_whitespace().any(|g| g == s))
                {
                    return Err(invalid_scope(asked));
                }
                self.user_tokens(ctx, authority, app, &user, asked, None, confidential)
            }
            _ => self.device_grant(ctx, authority, app, input),
        }
    }

    fn code_grant(
        &self,
        ctx: &RequestContext,
        authority: &str,
        app: &Client,
        input: &OpInput,
    ) -> Result<OpOutput, OpOutput> {
        let bad = || {
            invalid_grant(
                70_008,
                "The provided authorization code is invalid or has expired.",
            )
        };
        let code = input.body_str("code").unwrap_or("");
        // Spent on the first try, whatever comes of it.
        let Grant { username, data, .. } = self
            .dir
            .take_grant(&ctx.sandbox, &app.pool, "code", code)
            .ok_or_else(bad)?;
        if data["client"] != app.id.as_str() {
            return Err(bad());
        }
        if data["redirect_uri"].as_str() != input.body_str("redirect_uri") {
            return Err(invalid_grant(
                500_112,
                "The redirect URI does not match the one the code was issued for.",
            ));
        }
        let confidential = data["confidential"] == true;
        self.authenticate(app, input, confidential)?;
        match (data["challenge"].as_str(), input.body_str("code_verifier")) {
            (Some(c), Some(v)) if pkce_matches(c, v) => {}
            (None, None) => {}
            _ => {
                return Err(invalid_grant(
                    501_481,
                    "The code_verifier does not match the code_challenge.",
                ))
            }
        }
        let user = self.live_user(&ctx.sandbox, &app.pool, &username)?;
        self.user_tokens(
            ctx,
            authority,
            app,
            &user,
            data["scope"].as_str().unwrap_or(""),
            data["nonce"].as_str(),
            confidential,
        )
    }

    /// The application and tenant of an authorization request whose redirect URI is registered.
    /// Until then nothing may be sent anywhere.
    fn authorization(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(Client, String, String, bool), OpOutput> {
        let refused = |m: &str| page(400, &format!("<p>{}</p>", escape(m)));
        let id = param(input, "client_id").unwrap_or("");
        let app = apps::application(&self.host, &ctx.sandbox, id)
            .ok_or_else(|| refused("AADSTS700016: Application was not found in the directory."))?;
        let tenant = Self::registered_tenant(&app, input.param("tenant").unwrap_or(""), id)
            .map_err(|_| refused("AADSTS700016: Application was not found in the directory."))?;
        let uri = param(input, "redirect_uri").unwrap_or("");
        let confidential = redirect_kind(&app, uri).ok_or_else(|| {
            refused("AADSTS50011: The redirect URI does not match the ones configured for the application.")
        })?;
        Ok((app, tenant, uri.to_string(), confidential))
    }

    fn redirect_with(input: &OpInput, uri: &str, mut pairs: Vec<(&str, String)>) -> OpOutput {
        if let Some(state) = param(input, "state") {
            pairs.push(("state", state.to_string()));
        }
        let query = pairs
            .iter()
            .map(|(k, v)| format!("{k}={}", percent(v)))
            .collect::<Vec<_>>()
            .join("&");
        let sep = if uri.contains('?') { '&' } else { '?' };
        OpOutput::empty(302).with_header("location", format!("{uri}{sep}{query}"))
    }

    /// `GET` shows the sign-in form; `POST` checks the password and redirects with a code.
    pub(crate) fn authorize(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        submitted: bool,
    ) -> OpOutput {
        let (app, tenant, uri, confidential) = match self.authorization(ctx, input) {
            Ok(a) => a,
            Err(refused) => return refused,
        };
        let fail = |error: &str, description: &str| {
            Self::redirect_with(
                input,
                &uri,
                vec![
                    ("error", error.to_string()),
                    ("error_description", description.to_string()),
                ],
            )
        };
        if param(input, "response_type") != Some("code") {
            return fail(
                "unsupported_response_type",
                "AADSTS700051: only response_type=code is supported.",
            );
        }
        if param(input, "response_mode").is_some_and(|m| m != "query") {
            return fail(
                "invalid_request",
                "AADSTS900144: only response_mode=query is supported.",
            );
        }
        let scope = param(input, "scope").unwrap_or("");
        if self.scopes(&ctx.sandbox, &tenant, scope).is_none() {
            return fail(
                "invalid_scope",
                "AADSTS70011: The provided scope is not valid.",
            );
        }
        let challenge = param(input, "code_challenge");
        match (challenge, param(input, "code_challenge_method")) {
            (Some(_), Some("S256")) => {}
            (None, None) if confidential => {}
            _ => {
                return fail(
                    "invalid_request",
                    "AADSTS9002325: Proof Key for Code Exchange with S256 is required.",
                )
            }
        }
        let hidden: String = CARRIED
            .iter()
            .filter_map(|k| {
                Some(format!(
                    "<input type=\"hidden\" name=\"{k}\" value=\"{}\">",
                    escape(param(input, k)?)
                ))
            })
            .collect();
        // The form posts back to the path it was served from.
        let action = format!(
            "/{}/oauth2/v2.0/authorize",
            percent(input.param("tenant").unwrap_or(""))
        );
        if !submitted {
            return page(200, &credentials_form(&action, &hidden, "Sign in"));
        }
        let Some(user) = self.password_user(&ctx.sandbox, &app.pool, input) else {
            return page(
                400,
                &credentials_form(
                    &action,
                    &hidden,
                    "AADSTS50126: Error validating credentials due to invalid username or password.",
                ),
            );
        };
        let data = json!({"client": app.id, "redirect_uri": uri, "scope": scope,
            "challenge": challenge, "nonce": param(input, "nonce"), "confidential": confidential});
        match self.dir.issue_grant(
            &ctx.sandbox,
            &app.pool,
            "code",
            &user.username,
            data,
            CODE_SECS,
        ) {
            Ok(code) => Self::redirect_with(input, &uri, vec![("code", code)]),
            Err(_) => internal(),
        }
    }

    /// The user a submitted form names, if the password is theirs and they may sign in. An
    /// unknown name and a wrong password are not told apart.
    fn password_user(&self, sb: &SandboxId, pool: &str, input: &OpInput) -> Option<User> {
        let name = input.body_str("username")?.to_lowercase();
        let password = input.body_str("password")?;
        let user = self.dir.users(sb, pool).into_iter().find(|u| {
            u.attributes
                .get("userPrincipalName")
                .is_some_and(|n| n.to_lowercase() == name)
        })?;
        self.dir
            .check_password(sb, pool, &user.username, password)
            .ok()
    }

    fn devices(&self) -> Store<Device> {
        Store::new(self.host.state.clone(), DEVICES)
    }

    pub(crate) fn device_code(
        &self,
        ctx: &RequestContext,
        authority: &str,
        input: &OpInput,
    ) -> Result<OpOutput, OpOutput> {
        let id = input.body_str("client_id").unwrap_or("");
        let app =
            apps::application(&self.host, &ctx.sandbox, id).ok_or_else(|| unknown_client(id))?;
        let raw = input.param("tenant").unwrap_or("");
        let tenant = Self::registered_tenant(&app, raw, id)?;
        if app.settings["isFallbackPublicClient"] != true {
            return Err(oauth_error(
                401,
                "invalid_client",
                7_000_218,
                "The application does not allow public client flows (isFallbackPublicClient).",
            ));
        }
        let scope = input.body_str("scope").unwrap_or("");
        if self.scopes(&ctx.sandbox, &tenant, scope).is_none() {
            return Err(invalid_scope(scope));
        }
        let user_code = self
            .host
            .ids
            .pick_alphabet(9, b"BCDFGHJKLMNPQRSTVWXZ23456789");
        let device = self
            .dir
            .issue_grant(
                &ctx.sandbox,
                &app.pool,
                "device",
                &user_code,
                json!({"client": app.id}),
                DEVICE_SECS,
            )
            .map_err(|_| internal())?;
        let record = Device {
            client_id: app.id.clone(),
            scope: scope.to_string(),
            expires: self.dir.now() + DEVICE_SECS,
            user: None,
        };
        self.devices()
            .put(&ctx.sandbox, &user_code, &record)
            .map_err(|_| internal())?;
        self.dir
            .register(&ctx.sandbox, &format!("device:{user_code}"));
        let uri = format!("{authority}/{raw}/devicelogin");
        Ok(OpOutput::json(json!({
            "device_code": device,
            "user_code": user_code,
            "verification_uri": uri,
            "expires_in": DEVICE_SECS,
            "interval": 1,
            "message": format!("To sign in, open {uri} and enter the code {user_code}."),
        })))
    }

    /// The page a person opens to approve a device.
    pub(crate) fn device_page(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        submitted: bool,
    ) -> OpOutput {
        let action = format!(
            "/{}/devicelogin",
            percent(input.param("tenant").unwrap_or(""))
        );
        let code_field = "<input name=\"user_code\">";
        if !submitted {
            return page(
                200,
                &credentials_form(&action, code_field, "Enter the code"),
            );
        }
        let user_code = input
            .body_str("user_code")
            .unwrap_or("")
            .trim()
            .to_ascii_uppercase();
        let pending = self
            .devices()
            .get(&ctx.sandbox, &user_code)
            .filter(|d| d.expires > self.dir.now() && d.user.is_none())
            .and_then(|d| {
                let app = apps::application(&self.host, &ctx.sandbox, &d.client_id)?;
                Some((d, app))
            });
        let approved = pending.and_then(|(mut device, app)| {
            let user = self.password_user(&ctx.sandbox, &app.pool, input)?;
            device.user = Some(user.username);
            self.devices().put(&ctx.sandbox, &user_code, &device).ok()
        });
        match approved {
            Some(()) => page(200, "<p>You are signed in. Return to your device.</p>"),
            None => page(
                400,
                &credentials_form(
                    &action,
                    code_field,
                    "The code, username or password is wrong.",
                ),
            ),
        }
    }

    fn device_grant(
        &self,
        ctx: &RequestContext,
        authority: &str,
        app: &Client,
        input: &OpInput,
    ) -> Result<OpOutput, OpOutput> {
        self.authenticate(app, input, false)?;
        let token = input.body_str("device_code").unwrap_or("");
        let gone = || oauth_error(400, "expired_token", 70_020, "The device code has expired.");
        let grant = self
            .dir
            .grant(&ctx.sandbox, &app.pool, "device", token)
            .filter(|g| g.data["client"] == app.id.as_str())
            .ok_or_else(gone)?;
        let device = self
            .devices()
            .get(&ctx.sandbox, &grant.username)
            .ok_or_else(gone)?;
        let Some(username) = &device.user else {
            return Err(oauth_error(
                400,
                "authorization_pending",
                70_016,
                "Authorization is pending. Continue polling.",
            ));
        };
        self.dir
            .take_grant(&ctx.sandbox, &app.pool, "device", token)
            .ok_or_else(gone)?;
        self.devices().delete(&ctx.sandbox, &grant.username);
        let user = self.live_user(&ctx.sandbox, &app.pool, username)?;
        self.user_tokens(ctx, authority, app, &user, &device.scope, None, false)
    }

    /// OIDC `userinfo`, for an access token issued to a user for Graph with `openid`.
    pub(crate) fn user_info(&self, ctx: &RequestContext, input: &OpInput) -> OpOutput {
        let found = input
            .header("authorization")
            .and_then(mcle_identity::bearer)
            .and_then(tokens::verify)
            .filter(|c| {
                c["exp"]
                    .as_i64()
                    .is_some_and(|e| e > self.host.clock.now().unix_timestamp())
                    && c["aud"]
                        .as_str()
                        .is_some_and(|a| apps::GRAPH_AUDIENCES.contains(&a))
                    && c["scp"]
                        .as_str()
                        .is_some_and(|s| s.split(' ').any(|s| s == "openid"))
            })
            .and_then(|c| {
                let pool = apps::pool(c["tid"].as_str()?);
                self.dir
                    .users(&ctx.sandbox, &pool)
                    .into_iter()
                    .find(|u| c["oid"] == u.id.as_str() && u.enabled)
            });
        match found {
            Some(user) => {
                let mut claims = Self::user_claims(&user);
                claims.remove("upn");
                claims.insert("sub".into(), json!(user.id));
                OpOutput::json(Value::Object(claims))
            }
            None => OpOutput::json_status(
                401,
                json!({"error": {"code": "InvalidAuthenticationToken", "message": "Access token validation failure."}}),
            ),
        }
    }
}

fn invalid_scope(scope: &str) -> OpOutput {
    oauth_error(
        400,
        "invalid_scope",
        70_011,
        &format!("The provided value for the input parameter 'scope' is not valid: '{scope}'."),
    )
}

fn internal() -> OpOutput {
    oauth_error(
        500,
        "server_error",
        90_000,
        "The request could not be served.",
    )
}
