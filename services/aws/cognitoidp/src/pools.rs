//! Pools, app clients, domains, resource servers and groups.

use crate::{
    aws_scope, cognito_error, federation, invalid, not_found, only, required, users, Cognito,
    Result,
};
use mcle_engine_directory::{Client, Group, PasswordPolicy, Pool};
use mcle_sdk::RequestContext;
use serde_json::{json, Map, Value};

const POOL_MEMBERS: &[&str] = &[
    "PoolName",
    "Policies",
    "LambdaConfig",
    "AutoVerifiedAttributes",
    "AliasAttributes",
    "UsernameAttributes",
    "Schema",
    "MfaConfiguration",
    "UsernameConfiguration",
    "AdminCreateUserConfig",
    "UserPoolTags",
    "DeletionProtection",
    "VerificationMessageTemplate",
    "SmsVerificationMessage",
    "EmailVerificationMessage",
    "EmailVerificationSubject",
    "SmsAuthenticationMessage",
    "AccountRecoverySetting",
    "EmailConfiguration",
    "UserPoolAddOns",
    "UserPoolTier",
    "DeviceConfiguration",
    "SmsConfiguration",
];
pub const TRIGGERS: &[&str] = &[
    "PreSignUp",
    "PostConfirmation",
    "PreAuthentication",
    "PostAuthentication",
    "PreTokenGeneration",
    "CustomMessage",
    "DefineAuthChallenge",
    "CreateAuthChallenge",
    "VerifyAuthChallengeResponse",
];
const CLIENT_MEMBERS: &[&str] = &[
    "UserPoolId",
    "ClientId",
    "ClientName",
    "GenerateSecret",
    "RefreshTokenValidity",
    "AccessTokenValidity",
    "IdTokenValidity",
    "TokenValidityUnits",
    "ReadAttributes",
    "WriteAttributes",
    "ExplicitAuthFlows",
    "SupportedIdentityProviders",
    "CallbackURLs",
    "LogoutURLs",
    "DefaultRedirectURI",
    "AllowedOAuthFlows",
    "AllowedOAuthScopes",
    "AllowedOAuthFlowsUserPoolClient",
    "PreventUserExistenceErrors",
    "EnableTokenRevocation",
    "EnablePropagateAdditionalUserContextData",
    "AuthSessionValidity",
];
const AUTH_FLOWS: &[&str] = &[
    "ADMIN_NO_SRP_AUTH",
    "CUSTOM_AUTH_FLOW_ONLY",
    "USER_PASSWORD_AUTH",
    "ALLOW_ADMIN_USER_PASSWORD_AUTH",
    "ALLOW_CUSTOM_AUTH",
    "ALLOW_USER_PASSWORD_AUTH",
    "ALLOW_USER_SRP_AUTH",
    "ALLOW_REFRESH_TOKEN_AUTH",
];
const MFA_CONFIGURATIONS: [(&str, &str); 3] = [
    ("SoftwareTokenMfaConfiguration", "_totp"),
    ("SmsMfaConfiguration", "_sms"),
    ("EmailMfaConfiguration", "_email"),
];
const DEFAULT_PASSWORD_LENGTH: i64 = 8;

fn strings(v: &Value) -> Vec<&str> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn policy(body: &Value) -> Result<PasswordPolicy> {
    let policies = &body["Policies"];
    only(policies, &["PasswordPolicy"])?;
    let p = &policies["PasswordPolicy"];
    only(
        p,
        &[
            "MinimumLength",
            "RequireUppercase",
            "RequireLowercase",
            "RequireNumbers",
            "RequireSymbols",
            "TemporaryPasswordValidityDays",
        ],
    )?;
    let min = p["MinimumLength"]
        .as_i64()
        .unwrap_or(DEFAULT_PASSWORD_LENGTH);
    if !(6..=99).contains(&min) {
        return Err(invalid("MinimumLength must be between 6 and 99"));
    }
    if p["TemporaryPasswordValidityDays"]
        .as_i64()
        .is_some_and(|d| !(0..=365).contains(&d))
    {
        return Err(invalid(
            "TemporaryPasswordValidityDays must be between 0 and 365",
        ));
    }
    let flag = |k: &str| p[k].as_bool().unwrap_or(p.is_null());
    Ok(PasswordPolicy {
        min_length: usize::try_from(min).unwrap_or(8),
        lowercase: flag("RequireLowercase"),
        uppercase: flag("RequireUppercase"),
        numbers: flag("RequireNumbers"),
        symbols: flag("RequireSymbols"),
    })
}

fn check_pool(body: &Value) -> Result<()> {
    let addons = &body["UserPoolAddOns"];
    if !addons.is_null() && addons["AdvancedSecurityMode"] != "OFF" {
        return Err(invalid("MCLE does not support advanced security"));
    }
    only(&body["LambdaConfig"], TRIGGERS)?;
    if !matches!(
        body["MfaConfiguration"].as_str(),
        None | Some("OFF" | "ON" | "OPTIONAL")
    ) {
        return Err(invalid("MfaConfiguration must be OFF, ON or OPTIONAL"));
    }
    for (key, allowed) in [
        ("AutoVerifiedAttributes", &["email", "phone_number"][..]),
        ("UsernameAttributes", &["email", "phone_number"][..]),
        (
            "AliasAttributes",
            &["email", "phone_number", "preferred_username"][..],
        ),
    ] {
        if strings(&body[key]).iter().any(|a| !allowed.contains(a)) {
            return Err(invalid(format!("Invalid value in {key}")));
        }
    }
    if !strings(&body["UsernameAttributes"]).is_empty()
        && !strings(&body["AliasAttributes"]).is_empty()
    {
        return Err(invalid(
            "Only one of UsernameAttributes or AliasAttributes can be set",
        ));
    }
    Ok(())
}

/// The pool's custom attributes, stored under their `custom:` names.
pub fn schema(body: &Value) -> Result<Vec<Value>> {
    let mut out = vec![];
    for a in body["Schema"].as_array().into_iter().flatten() {
        let name = required(a, "Name")?;
        if users::STANDARD.contains(&name) {
            out.push(a.clone());
            continue;
        }
        let bare = name.strip_prefix("custom:").unwrap_or(name);
        if bare.is_empty() || bare.len() > 20 {
            return Err(invalid("Custom attribute names have 1 to 20 characters"));
        }
        let mut a = a.clone();
        a["Name"] = json!(format!("custom:{bare}"));
        out.push(a);
    }
    Ok(out)
}

fn pool_arn(pool: &Pool) -> String {
    format!(
        "arn:aws:cognito-idp:{}:{}:userpool/{}",
        pool.settings["_region"].as_str().unwrap_or_default(),
        pool.settings["_account"].as_str().unwrap_or_default(),
        pool.id
    )
}

fn pool_view(pool: &Pool, users: usize) -> Value {
    let mut out: Map<String, Value> = pool
        .settings
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| !k.starts_with('_') && *k != "PoolName")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let schema = out.remove("Schema").unwrap_or_else(|| json!([]));
    let p = &pool.policy;
    let days = pool.settings["Policies"]["PasswordPolicy"]["TemporaryPasswordValidityDays"]
        .as_i64()
        .unwrap_or(7);
    out.insert(
        "Policies".into(),
        json!({"PasswordPolicy": {
            "MinimumLength": p.min_length,
            "RequireLowercase": p.lowercase,
            "RequireUppercase": p.uppercase,
            "RequireNumbers": p.numbers,
            "RequireSymbols": p.symbols,
            "TemporaryPasswordValidityDays": days,
        }}),
    );
    out.insert("SchemaAttributes".into(), schema);
    out.entry("LambdaConfig").or_insert_with(|| json!({}));
    out.entry("MfaConfiguration")
        .or_insert_with(|| json!("OFF"));
    out.insert("Id".into(), json!(pool.id));
    out.insert("Name".into(), json!(pool.name));
    out.insert("Arn".into(), json!(pool_arn(pool)));
    out.insert("CreationDate".into(), json!(pool.created));
    out.insert("LastModifiedDate".into(), json!(pool.updated));
    out.insert("EstimatedNumberOfUsers".into(), json!(users));
    Value::Object(out)
}

fn validity(body: &Value, key: &str, unit_key: &str, default: (i64, &str)) -> Result<i64> {
    let unit = match body["TokenValidityUnits"][unit_key].as_str() {
        Some(u) => u,
        None => default.1,
    };
    let scale = match unit {
        "seconds" => 1,
        "minutes" => 60,
        "hours" => 3600,
        "days" => 86400,
        _ => return Err(invalid("Invalid token validity unit")),
    };
    let secs = match body[key].as_i64() {
        Some(0) | None => {
            return Ok(if key == "RefreshTokenValidity" {
                30 * 86400
            } else {
                3600
            })
        }
        Some(v) => v.checked_mul(scale),
    };
    let (min, max) = if key == "RefreshTokenValidity" {
        (3600, 315_360_000)
    } else {
        (300, 86400)
    };
    secs.filter(|s| (min..=max).contains(s))
        .ok_or_else(|| invalid(format!("Invalid range for token validity: {key}")))
}

/// Lifetimes of the ID, access and refresh tokens of a client, in seconds.
pub fn lifetimes(client: &Client) -> (i64, i64, i64) {
    let s = &client.settings;
    let of = |k, u, d| validity(s, k, u, d).unwrap_or(3600);
    (
        of("IdTokenValidity", "IdToken", (1, "hours")),
        of("AccessTokenValidity", "AccessToken", (1, "hours")),
        of("RefreshTokenValidity", "RefreshToken", (30, "days")),
    )
}

pub fn auth_flows(client: &Client) -> Vec<&str> {
    match client.settings.get("ExplicitAuthFlows") {
        Some(f) if !strings(f).is_empty() => strings(f),
        _ => vec![
            "ALLOW_REFRESH_TOKEN_AUTH",
            "ALLOW_USER_SRP_AUTH",
            "ALLOW_CUSTOM_AUTH",
        ],
    }
}

fn check_client(body: &Value, providers: &[&str]) -> Result<()> {
    only(body, CLIENT_MEMBERS)?;
    if strings(&body["ExplicitAuthFlows"])
        .iter()
        .any(|f| !AUTH_FLOWS.contains(f))
    {
        return Err(invalid("Invalid ExplicitAuthFlows"));
    }
    if strings(&body["SupportedIdentityProviders"])
        .iter()
        .any(|p| *p != "COGNITO" && !providers.contains(p))
    {
        return Err(invalid("The provider does not exist for the User Pool"));
    }
    if strings(&body["AllowedOAuthFlows"])
        .iter()
        .any(|f| !matches!(*f, "code" | "client_credentials"))
    {
        return Err(invalid(
            "MCLE supports the code and client_credentials OAuth flows",
        ));
    }
    if body["EnablePropagateAdditionalUserContextData"] == true {
        return Err(invalid("MCLE does not support user context data"));
    }
    if !matches!(
        body["PreventUserExistenceErrors"].as_str(),
        None | Some("LEGACY" | "ENABLED")
    ) {
        return Err(invalid(
            "PreventUserExistenceErrors must be LEGACY or ENABLED",
        ));
    }
    if body["AuthSessionValidity"]
        .as_i64()
        .is_some_and(|m| !(3..=15).contains(&m))
    {
        return Err(invalid("AuthSessionValidity must be between 3 and 15"));
    }
    for url in strings(&body["CallbackURLs"])
        .into_iter()
        .chain(strings(&body["LogoutURLs"]))
    {
        if !url.contains(':') || url.contains(['#', '\r', '\n', ' ']) {
            return Err(invalid(format!("Invalid redirect URL {url}")));
        }
    }
    validity(body, "IdTokenValidity", "IdToken", (1, "hours"))?;
    validity(body, "AccessTokenValidity", "AccessToken", (1, "hours"))?;
    validity(body, "RefreshTokenValidity", "RefreshToken", (30, "days"))?;
    Ok(())
}

fn client_view(c: &Client) -> Value {
    let mut out = c.settings.clone();
    if let Some(o) = out.as_object_mut() {
        o.remove("GenerateSecret");
        o.insert("ClientId".into(), json!(c.id));
        o.insert("ClientName".into(), json!(c.name));
        o.insert("UserPoolId".into(), json!(c.pool));
        o.insert("CreationDate".into(), json!(c.created));
        o.insert("LastModifiedDate".into(), json!(c.updated));
        o.entry("RefreshTokenValidity").or_insert(json!(30));
        o.entry("EnableTokenRevocation").or_insert(json!(true));
        o.entry("AllowedOAuthFlowsUserPoolClient")
            .or_insert(json!(false));
        o.entry("AuthSessionValidity").or_insert(json!(3));
        o.entry("PreventUserExistenceErrors")
            .or_insert(json!("LEGACY"));
        if let Some(s) = &c.secret {
            o.insert("ClientSecret".into(), json!(s));
        }
    }
    json!({"UserPoolClient": out})
}

fn group_view(pool: &str, g: &Group) -> Value {
    let mut out = json!({
        "GroupName": g.name,
        "UserPoolId": pool,
        "CreationDate": g.created,
        "LastModifiedDate": g.updated,
    });
    if let Some(d) = &g.description {
        out["Description"] = json!(d);
    }
    if let Some(r) = &g.role_arn {
        out["RoleArn"] = json!(r);
    }
    if let Some(p) = g.precedence {
        out["Precedence"] = json!(p);
    }
    out
}

/// A page of `items`, whose token is the next offset.
pub fn page(items: Vec<Value>, body: &Value, limit: &str, token: &str) -> (Vec<Value>, Value) {
    let size = body[limit]
        .as_u64()
        .filter(|n| *n > 0)
        .unwrap_or(60)
        .min(60);
    let size = usize::try_from(size).unwrap_or(60);
    let from = body[token]
        .as_str()
        .and_then(|t| t.parse::<usize>().ok())
        .unwrap_or(0)
        .min(items.len());
    let to = from.saturating_add(size).min(items.len());
    let next = (to < items.len()).then(|| to.to_string());
    (items[from..to].to_vec(), json!(next))
}

pub fn paged(key: &str, items: Vec<Value>, body: &Value, limit: &str, token: &str) -> Value {
    let (items, next) = page(items, body, limit, token);
    let mut out = json!({ key: items });
    if !next.is_null() {
        out[token] = next;
    }
    out
}

impl Cognito {
    pub(crate) fn create_pool(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        only(body, POOL_MEMBERS)?;
        check_pool(body)?;
        let name = required(body, "PoolName")?;
        let (account, region) = aws_scope(ctx);
        let mut settings = body.clone();
        settings["Schema"] = json!(schema(body)?);
        settings["_account"] = json!(account);
        settings["_region"] = json!(region);
        let now = self.dir.now();
        let pool = Pool {
            id: format!("{region}_{}", self.host.ids.alnum(9)),
            name: name.to_string(),
            created: now,
            updated: now,
            policy: policy(body)?,
            settings,
        };
        self.dir
            .create_pool(&ctx.sandbox, &pool)
            .map_err(cognito_error)?;
        Ok(json!({"UserPool": pool_view(&pool, 0)}))
    }

    pub(crate) fn describe_pool(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        let users = self.dir.users(&ctx.sandbox, &pool.id).len();
        Ok(json!({"UserPool": pool_view(&pool, users)}))
    }

    /// As on AWS, members left out go back to their defaults.
    pub(crate) fn update_pool(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let mut members = POOL_MEMBERS.to_vec();
        members.push("UserPoolId");
        only(body, &members)?;
        check_pool(body)?;
        let mut pool = self.pool_of(ctx, body)?;
        for immutable in [
            "Schema",
            "UsernameAttributes",
            "AliasAttributes",
            "UsernameConfiguration",
        ] {
            if !body[immutable].is_null() && body[immutable] != pool.settings[immutable] {
                return Err(invalid(format!("{immutable} cannot be changed")));
            }
        }
        let mut settings = body.clone();
        if let Some(o) = settings.as_object_mut() {
            o.remove("UserPoolId");
        }
        for keep in [
            "Schema",
            "UsernameAttributes",
            "AliasAttributes",
            "UsernameConfiguration",
            "_account",
            "_region",
            "_domain",
            "_resourceServers",
            "_identityProviders",
            "_ui",
            "_totp",
            "_sms",
            "_email",
        ] {
            if !pool.settings[keep].is_null() {
                settings[keep] = pool.settings[keep].clone();
            }
        }
        pool.policy = policy(body)?;
        pool.settings = settings;
        pool.updated = self.dir.now();
        self.dir
            .save_pool(&ctx.sandbox, &pool)
            .map_err(cognito_error)?;
        Ok(json!({}))
    }

    pub(crate) fn delete_pool(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        if pool.settings["DeletionProtection"] == "ACTIVE" {
            return Err(invalid(
                "The user pool cannot be deleted because deletion protection is activated.",
            ));
        }
        self.dir
            .delete_pool(&ctx.sandbox, &pool.id)
            .map_err(cognito_error)?;
        Ok(json!({}))
    }

    pub(crate) fn list_pools(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (account, region) = aws_scope(ctx);
        let items = self
            .dir
            .pools(&ctx.sandbox)
            .into_iter()
            .filter(|p| {
                p.settings["_account"] == account.as_str()
                    && p.settings["_region"] == region.as_str()
            })
            .map(|p| {
                json!({"Id": p.id, "Name": p.name, "CreationDate": p.created,
                    "LastModifiedDate": p.updated,
                    "LambdaConfig": p.settings.get("LambdaConfig").cloned().unwrap_or_else(|| json!({}))})
            })
            .collect();
        Ok(paged("UserPools", items, body, "MaxResults", "NextToken"))
    }

    pub(crate) fn set_mfa_config(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        only(
            body,
            &[
                "UserPoolId",
                "MfaConfiguration",
                "SoftwareTokenMfaConfiguration",
                "SmsMfaConfiguration",
                "EmailMfaConfiguration",
            ],
        )?;
        check_pool(&json!({"MfaConfiguration": body["MfaConfiguration"]}))?;
        let mut pool = self.pool_of(ctx, body)?;
        if !body["MfaConfiguration"].is_null() {
            pool.settings["MfaConfiguration"] = body["MfaConfiguration"].clone();
        }
        for (member, key) in MFA_CONFIGURATIONS {
            if !body[member].is_null() {
                pool.settings[key] = body[member].clone();
            }
        }
        pool.updated = self.dir.now();
        self.dir
            .save_pool(&ctx.sandbox, &pool)
            .map_err(cognito_error)?;
        self.get_mfa_config(ctx, body)
    }

    pub(crate) fn get_mfa_config(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        let mut out = json!({
            "MfaConfiguration": pool.settings["MfaConfiguration"].as_str().unwrap_or("OFF")
        });
        for (member, key) in MFA_CONFIGURATIONS {
            if !pool.settings[key].is_null() {
                out[member] = pool.settings[key].clone();
            }
        }
        Ok(out)
    }

    pub(crate) fn create_client(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        check_client(body, &federation::provider_names(&pool))?;
        let name = required(body, "ClientName")?;
        let mut settings = body.clone();
        if let Some(o) = settings.as_object_mut() {
            for k in ["UserPoolId", "ClientName", "ClientId"] {
                o.remove(k);
            }
        }
        let now = self.dir.now();
        let client = Client {
            id: self
                .host
                .ids
                .pick_alphabet(26, b"abcdefghijklmnopqrstuvwxyz0123456789"),
            pool: pool.id,
            name: name.to_string(),
            // Drawn from the system, unlike ids: it authenticates the client.
            secret: (body["GenerateSecret"] == true)
                .then(users::random_secret)
                .transpose()?,
            created: now,
            updated: now,
            settings,
        };
        self.dir
            .save_client(&ctx.sandbox, &client)
            .map_err(cognito_error)?;
        Ok(client_view(&client))
    }

    fn own_client(&self, ctx: &RequestContext, body: &Value) -> Result<Client> {
        Ok(self.pool_client(ctx, body)?.1)
    }

    pub(crate) fn describe_client(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        Ok(client_view(&self.own_client(ctx, body)?))
    }

    pub(crate) fn update_client(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        check_client(body, &federation::provider_names(&self.pool_of(ctx, body)?))?;
        if !body["GenerateSecret"].is_null() {
            return Err(invalid("GenerateSecret cannot be changed"));
        }
        let mut client = self.own_client(ctx, body)?;
        let mut settings = body.clone();
        if let Some(o) = settings.as_object_mut() {
            for k in ["UserPoolId", "ClientName", "ClientId"] {
                o.remove(k);
            }
        }
        if let Some(n) = body["ClientName"].as_str() {
            client.name = n.to_string();
        }
        client.settings = settings;
        client.updated = self.dir.now();
        self.dir
            .save_client(&ctx.sandbox, &client)
            .map_err(cognito_error)?;
        Ok(client_view(&client))
    }

    pub(crate) fn delete_client(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let client = self.own_client(ctx, body)?;
        self.dir
            .delete_client(&ctx.sandbox, &client.pool, &client.id)
            .map_err(cognito_error)?;
        Ok(json!({}))
    }

    pub(crate) fn list_clients(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        let items = self
            .dir
            .clients(&ctx.sandbox, &pool.id)
            .into_iter()
            .map(|c| json!({"ClientId": c.id, "ClientName": c.name, "UserPoolId": c.pool}))
            .collect();
        Ok(paged(
            "UserPoolClients",
            items,
            body,
            "MaxResults",
            "NextToken",
        ))
    }

    fn domain_owner(&self, ctx: &RequestContext, domain: &str) -> Option<Pool> {
        self.dir
            .pools(&ctx.sandbox)
            .into_iter()
            .find(|p| p.settings["_domain"] == domain)
    }

    pub(crate) fn create_domain(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        only(body, &["UserPoolId", "Domain"])?;
        let mut pool = self.pool_of(ctx, body)?;
        let domain = required(body, "Domain")?;
        if self.domain_owner(ctx, domain).is_some() || !pool.settings["_domain"].is_null() {
            return Err(invalid("Domain already associated with another user pool."));
        }
        pool.settings["_domain"] = json!(domain);
        self.dir
            .save_pool(&ctx.sandbox, &pool)
            .map_err(cognito_error)?;
        Ok(json!({}))
    }

    pub(crate) fn describe_domain(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let domain = required(body, "Domain")?;
        let (account, _) = aws_scope(ctx);
        Ok(match self.domain_owner(ctx, domain) {
            Some(p) if p.settings["_account"] == account.as_str() => json!({"DomainDescription": {
                "Domain": domain, "UserPoolId": p.id, "AWSAccountId": account, "Status": "ACTIVE",
            }}),
            _ => json!({"DomainDescription": {}}),
        })
    }

    pub(crate) fn delete_domain(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let mut pool = self.pool_of(ctx, body)?;
        if pool.settings["_domain"] != required(body, "Domain")? {
            return Err(invalid("No such domain or user pool exists."));
        }
        if let Some(o) = pool.settings.as_object_mut() {
            o.remove("_domain");
        }
        self.dir
            .save_pool(&ctx.sandbox, &pool)
            .map_err(cognito_error)?;
        Ok(json!({}))
    }

    pub(crate) fn put_resource_server(
        &self,
        ctx: &RequestContext,
        body: &Value,
        update: bool,
    ) -> Result<Value> {
        only(body, &["UserPoolId", "Identifier", "Name", "Scopes"])?;
        let mut pool = self.pool_of(ctx, body)?;
        let id = required(body, "Identifier")?.to_string();
        required(body, "Name")?;
        let exists = !pool.settings["_resourceServers"][&id].is_null();
        if update && !exists {
            return Err(not_found("Resource server does not exist."));
        }
        if !update && exists {
            return Err(invalid("A resource server with this identifier exists."));
        }
        if !pool.settings["_resourceServers"].is_object() {
            pool.settings["_resourceServers"] = json!({});
        }
        let record = body.clone();
        pool.settings["_resourceServers"][&id] = record.clone();
        self.dir
            .save_pool(&ctx.sandbox, &pool)
            .map_err(cognito_error)?;
        Ok(json!({"ResourceServer": record}))
    }

    pub(crate) fn describe_resource_server(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        match &pool.settings["_resourceServers"][required(body, "Identifier")?] {
            Value::Null => Err(not_found("Resource server does not exist.")),
            r => Ok(json!({ "ResourceServer": r })),
        }
    }

    pub(crate) fn delete_resource_server(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value> {
        let mut pool = self.pool_of(ctx, body)?;
        let id = required(body, "Identifier")?;
        pool.settings["_resourceServers"]
            .as_object_mut()
            .and_then(|o| o.remove(id))
            .ok_or_else(|| not_found("Resource server does not exist."))?;
        self.dir
            .save_pool(&ctx.sandbox, &pool)
            .map_err(cognito_error)?;
        Ok(json!({}))
    }

    pub(crate) fn list_resource_servers(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        let items = pool.settings["_resourceServers"]
            .as_object()
            .map(|o| o.values().cloned().collect())
            .unwrap_or_default();
        Ok(paged(
            "ResourceServers",
            items,
            body,
            "MaxResults",
            "NextToken",
        ))
    }

    pub(crate) fn put_group(
        &self,
        ctx: &RequestContext,
        body: &Value,
        update: bool,
    ) -> Result<Value> {
        only(
            body,
            &[
                "GroupName",
                "UserPoolId",
                "Description",
                "RoleArn",
                "Precedence",
            ],
        )?;
        let pool = self.pool_of(ctx, body)?;
        let name = required(body, "GroupName")?;
        if name.len() > 128 || name.chars().any(|c| c.is_whitespace() || c == '/') {
            return Err(invalid("Invalid GroupName"));
        }
        let now = self.dir.now();
        let mut group = if update {
            self.dir
                .group(&ctx.sandbox, &pool.id, name)
                .map_err(cognito_error)?
        } else {
            Group {
                name: name.to_string(),
                description: None,
                role_arn: None,
                precedence: None,
                created: now,
                updated: now,
            }
        };
        if let Some(d) = body["Description"].as_str() {
            group.description = Some(d.to_string());
        }
        if let Some(r) = body["RoleArn"].as_str() {
            group.role_arn = Some(r.to_string());
        }
        if let Some(p) = body["Precedence"].as_i64() {
            group.precedence = Some(p.max(0));
        }
        group.updated = now;
        if update {
            self.dir.save_group(&ctx.sandbox, &pool.id, &group)
        } else {
            self.dir.create_group(&ctx.sandbox, &pool.id, &group)
        }
        .map_err(cognito_error)?;
        Ok(json!({"Group": group_view(&pool.id, &group)}))
    }

    pub(crate) fn get_group(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        let g = self
            .dir
            .group(&ctx.sandbox, &pool.id, required(body, "GroupName")?)
            .map_err(cognito_error)?;
        Ok(json!({"Group": group_view(&pool.id, &g)}))
    }

    pub(crate) fn delete_group(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        self.dir
            .delete_group(&ctx.sandbox, &pool.id, required(body, "GroupName")?)
            .map_err(cognito_error)?;
        Ok(json!({}))
    }

    pub(crate) fn list_groups(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        let items = self
            .dir
            .groups(&ctx.sandbox, &pool.id)
            .iter()
            .map(|g| group_view(&pool.id, g))
            .collect();
        Ok(paged("Groups", items, body, "Limit", "NextToken"))
    }

    pub(crate) fn list_users_in_group(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool = self.pool_of(ctx, body)?;
        let group = required(body, "GroupName")?;
        self.dir
            .group(&ctx.sandbox, &pool.id, group)
            .map_err(cognito_error)?;
        let items = self
            .dir
            .users(&ctx.sandbox, &pool.id)
            .iter()
            .filter(|u| u.groups.contains(group))
            .map(|u| users::user_view(u, "Attributes"))
            .collect();
        Ok(paged("Users", items, body, "Limit", "NextToken"))
    }

    pub(crate) fn membership(
        &self,
        ctx: &RequestContext,
        body: &Value,
        add: bool,
    ) -> Result<Value> {
        let (pool, mut user) = self.admin_user(ctx, body)?;
        let group = required(body, "GroupName")?;
        self.dir
            .group(&ctx.sandbox, &pool.id, group)
            .map_err(cognito_error)?;
        if add {
            user.groups.insert(group.to_string());
        } else {
            user.groups.remove(group);
        }
        self.dir
            .save_user(&ctx.sandbox, &pool.id, &user)
            .map_err(cognito_error)?;
        Ok(json!({}))
    }

    pub(crate) fn groups_for_user(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, user) = self.admin_user(ctx, body)?;
        let items = self
            .dir
            .groups(&ctx.sandbox, &pool.id)
            .iter()
            .filter(|g| user.groups.contains(&g.name))
            .map(|g| group_view(&pool.id, g))
            .collect();
        Ok(paged("Groups", items, body, "Limit", "NextToken"))
    }
}
