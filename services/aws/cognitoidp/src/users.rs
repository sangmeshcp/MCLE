//! Users: administration, self-service sign-up and recovery, and the messages with codes.

use crate::extras::Extra;
use crate::{
    bad_credentials, cognito_error, fail, invalid, no_such_user, not_authorized, only, pool_name,
    pools, required, srp, Cognito, Result,
};
use mcle_engine_directory::{Client, PasswordHash, Pool, User, UserStatus};
use mcle_engine_mail::{Channel, Limits, Outbound, Outcome, MAX_MESSAGE};
use mcle_sdk::{CloudError, RequestContext};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const STANDARD: &[&str] = &[
    "sub",
    "name",
    "given_name",
    "family_name",
    "middle_name",
    "nickname",
    "preferred_username",
    "profile",
    "picture",
    "website",
    "email",
    "email_verified",
    "gender",
    "birthdate",
    "zoneinfo",
    "locale",
    "phone_number",
    "phone_number_verified",
    "address",
    "updated_at",
];
const VERIFIED: &[&str] = &["email_verified", "phone_number_verified"];
const MAX_ATTRIBUTE_LEN: usize = 2048;
pub const CONFIRM_TTL: i64 = 24 * 3600;
const RESET_TTL: i64 = 3600;
const DEFAULT_SENDER: &str = "no-reply@verificationemail.com";

/// A secret no seed predicts: client secrets and temporary passwords.
pub fn random_secret() -> Result<String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| CloudError::internal("system RNG failed"))?;
    Ok(bytes
        .iter()
        .map(|b| (b"abcdefghijklmnopqrstuvwxyz0123456789"[usize::from(*b) % 36]) as char)
        .collect())
}

fn attribute_list(user: &User) -> Vec<Value> {
    std::iter::once(("sub", user.id.as_str()))
        .chain(
            user.attributes
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str())),
        )
        .map(|(k, v)| json!({"Name": k, "Value": v}))
        .collect()
}

fn status(user: &User) -> &'static str {
    match user.status {
        UserStatus::Unconfirmed => "UNCONFIRMED",
        UserStatus::Confirmed => "CONFIRMED",
        UserStatus::ResetRequired => "RESET_REQUIRED",
        UserStatus::ForceChangePassword => "FORCE_CHANGE_PASSWORD",
    }
}

/// `UserType`; `attributes` is the member name, which differs between operations.
pub fn user_view(user: &User, attributes: &str) -> Value {
    json!({
        "Username": user.username,
        attributes: attribute_list(user),
        "UserCreateDate": user.created,
        "UserLastModifiedDate": user.updated,
        "Enabled": user.enabled,
        "UserStatus": status(user),
    })
}

fn declared<'a>(pool: &'a Pool, name: &str) -> Option<&'a Value> {
    pool.settings["Schema"]
        .as_array()?
        .iter()
        .find(|a| a["Name"] == name)
}

fn uses(pool: &Pool, key: &str, value: &str) -> bool {
    pool.settings[key]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == value))
}

pub fn normalize(pool: &Pool, name: &str) -> String {
    if pool.settings["UsernameConfiguration"]["CaseSensitive"] == false {
        name.to_lowercase()
    } else {
        name.to_string()
    }
}

/// The attributes of a request, checked against the pool and, for a user writing their own,
/// against the client's `WriteAttributes`.
pub fn attributes(
    pool: &Pool,
    client: Option<&Client>,
    list: &Value,
    admin: bool,
) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for a in list.as_array().into_iter().flatten() {
        let name = required(a, "Name")?;
        let value = a["Value"].as_str().unwrap_or_default();
        if name == "sub" {
            return Err(invalid("sub cannot be set"));
        }
        if !STANDARD.contains(&name) && declared(pool, name).is_none() {
            return Err(invalid(format!(
                "Type for attribute {{{name}}} could not be determined"
            )));
        }
        if value.len() > MAX_ATTRIBUTE_LEN {
            return Err(invalid(format!("Attribute {name} is too long")));
        }
        if !admin {
            if VERIFIED.contains(&name) {
                return Err(not_authorized(
                    "A client attempted to write unauthorized attribute",
                ));
            }
            if declared(pool, name).is_some_and(|d| d["Mutable"] == false) && client.is_none() {
                return Err(invalid(format!(
                    "Cannot modify an immutable attribute: {name}"
                )));
            }
            let writable = client.and_then(|c| c.settings["WriteAttributes"].as_array());
            if writable.is_some_and(|w| !w.is_empty() && !w.iter().any(|v| v == name)) {
                return Err(not_authorized(
                    "A client attempted to write unauthorized attribute",
                ));
            }
        }
        out.insert(name.to_string(), value.to_string());
    }
    Ok(out)
}

/// The name and value of the contact a code goes to: a verified one only, unless `any`.
pub fn contact(user: &User, any: bool) -> Option<(&'static str, &str)> {
    [
        ("email", "email_verified"),
        ("phone_number", "phone_number_verified"),
    ]
    .into_iter()
    .find_map(|(name, verified)| {
        let value = user.attributes.get(name)?;
        (any || user.attributes.get(verified).is_some_and(|v| v == "true"))
            .then_some((name, value.as_str()))
    })
}

fn masked(name: &str, value: &str) -> String {
    let first: String = value.chars().take(1).collect();
    match value.split_once('@') {
        Some((_, domain)) if name == "email" => {
            let d: String = domain.chars().take(1).collect();
            format!("{first}***@{d}***")
        }
        _ => {
            let chars: Vec<char> = value.chars().collect();
            let tail: String = chars[chars.len().saturating_sub(4)..].iter().collect();
            format!("+*******{tail}")
        }
    }
}

fn delivery(name: &str, value: &str) -> Value {
    json!({
        "Destination": masked(name, value),
        "DeliveryMedium": if name == "email" { "EMAIL" } else { "SMS" },
        "AttributeName": name,
    })
}

impl Cognito {
    /// The user an identifier signs in as: the username, the `sub`, or an alias attribute.
    pub(crate) fn find_user(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        identifier: &str,
    ) -> Option<User> {
        let name = normalize(pool, identifier);
        if let Ok(u) = self.dir.user(&ctx.sandbox, &pool.id, &name) {
            return Some(u);
        }
        let users = self.dir.users(&ctx.sandbox, &pool.id);
        users.into_iter().find(|u| {
            u.id == identifier
                || ["email", "phone_number", "preferred_username"]
                    .into_iter()
                    .any(|a| {
                        let by_name = uses(pool, "UsernameAttributes", a);
                        let by_alias = uses(pool, "AliasAttributes", a)
                            && u.attributes
                                .get(&format!("{a}_verified"))
                                .is_none_or(|v| v == "true");
                        (by_name || by_alias)
                            && u.attributes
                                .get(a)
                                .is_some_and(|v| normalize(pool, v) == name)
                    })
        })
    }

    /// Stores what verifies `password` from now on, after checking the pool's policy.
    pub(crate) fn set_password(&self, pool: &Pool, user: &mut User, password: &str) -> Result<()> {
        pool.policy.check(password).map_err(cognito_error)?;
        user.password = Some(PasswordHash::new(password).map_err(cognito_error)?);
        user.srp = srp::verifier(pool_name(&pool.id), &user.username, password);
        user.updated = self.dir.now();
        user.password_expires = None;
        Ok(())
    }

    pub(crate) fn save(&self, ctx: &RequestContext, pool: &Pool, user: &User) -> Result<()> {
        self.dir
            .save_user(&ctx.sandbox, &pool.id, user)
            .map_err(cognito_error)
    }

    /// Captures `text` for the user in the mailbox. Nothing is sent.
    async fn send(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        client_id: &str,
        user: &User,
        (name, to): (&str, &str),
        (source, subject, text): (&str, &str, String),
    ) -> Result<()> {
        let request = json!({"codeParameter": "{####}", "usernameParameter": "{username}"});
        let custom = self
            .trigger(
                ctx,
                pool,
                ("CustomMessage", source),
                client_id,
                user,
                request,
            )
            .await?;
        let email = name == "email";
        let template = custom[if email { "emailMessage" } else { "smsMessage" }].as_str();
        let code = text.rsplit(' ').next().unwrap_or_default();
        let text = template.map_or_else(
            || text.clone(),
            |t| {
                t.replace("{####}", code)
                    .replace("{username}", &user.username)
            },
        );
        let from = pool.settings["EmailConfiguration"]["From"]
            .as_str()
            .unwrap_or(if email { DEFAULT_SENDER } else { "" });
        let message = Outbound {
            channel: if email { Channel::Email } else { Channel::Sms },
            from: from.to_string(),
            to: vec![to.to_string()],
            subject: email.then(|| {
                custom["emailSubject"]
                    .as_str()
                    .unwrap_or(subject)
                    .to_string()
            }),
            text: Some(text),
            ..Default::default()
        };
        self.mail
            .send(
                &ctx.sandbox,
                &ctx.scope,
                "cognito-idp",
                self.host.ids.uuid().to_string(),
                message,
                Limits {
                    recipients: 1,
                    bytes: MAX_MESSAGE,
                },
                &|_| Outcome::Delivered,
            )
            .map_err(|_| {
                fail(
                    "CodeDeliveryFailureException",
                    "The verification message could not be delivered.",
                )
            })?;
        Ok(())
    }

    /// Issues a code for `purpose` and captures the message carrying it.
    pub(crate) async fn send_code(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        client_id: &str,
        user: &User,
        to: (&str, &str),
        (purpose, source, ttl): (&str, &str, i64),
    ) -> Result<Value> {
        let code = self
            .dir
            .issue_code(&ctx.sandbox, &pool.id, &user.username, purpose, ttl)
            .map_err(cognito_error)?;
        let text = format!("Your verification code is {code}");
        self.send(
            ctx,
            pool,
            client_id,
            user,
            to,
            (source, "Your verification code", text),
        )
        .await?;
        Ok(delivery(to.0, to.1))
    }

    fn check_new_identifiers(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        attributes: &BTreeMap<String, String>,
        except: &str,
    ) -> Result<()> {
        for a in ["email", "phone_number", "preferred_username"] {
            if !uses(pool, "UsernameAttributes", a) {
                continue;
            }
            let Some(value) = attributes.get(a) else {
                continue;
            };
            if self
                .find_user(ctx, pool, value)
                .is_some_and(|u| u.username != except)
            {
                return Err(fail(
                    "UsernameExistsException",
                    format!("An account with the {a} already exists."),
                ));
            }
        }
        Ok(())
    }

    /// A user record not yet stored. With `UsernameAttributes` the username given is the
    /// email or phone number, and the stored name is the `sub`.
    fn new_user(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        username: &str,
        mut attributes: BTreeMap<String, String>,
    ) -> Result<User> {
        if username.is_empty()
            || username.len() > 128
            || username
                .chars()
                .any(|c| c.is_whitespace() || c == '/' || c.is_control())
        {
            return Err(invalid("Invalid username"));
        }
        let id = self.host.ids.uuid().to_string();
        let by_attribute = ["email", "phone_number"]
            .into_iter()
            .filter(|a| uses(pool, "UsernameAttributes", a))
            .collect::<Vec<_>>();
        let name = if by_attribute.is_empty() {
            if ["email", "phone_number"]
                .into_iter()
                .any(|a| uses(pool, "AliasAttributes", a) && a == "email" && username.contains('@'))
            {
                return Err(invalid(
                    "Username cannot be of email format, since user pool is configured for email alias.",
                ));
            }
            normalize(pool, username)
        } else {
            let kind = if username.contains('@') {
                "email"
            } else {
                "phone_number"
            };
            if !by_attribute.contains(&kind) {
                return Err(invalid("Username should be an email or phone number."));
            }
            attributes.insert(kind.into(), username.to_string());
            id.clone()
        };
        self.check_new_identifiers(ctx, pool, &attributes, "")?;
        let now = self.dir.now();
        Ok(User {
            id,
            username: name,
            attributes,
            password: None,
            srp: None,
            status: UserStatus::Unconfirmed,
            password_expires: None,
            enabled: true,
            groups: Default::default(),
            totp: None,
            totp_pending: None,
            mfa_enabled: false,
            created: now,
            updated: now,
        })
    }

    fn temporary_password(&self, pool: &Pool) -> Result<String> {
        let mut p = random_secret()?;
        while p.len() < pool.policy.min_length {
            p.push_str(&random_secret()?);
        }
        Ok(format!("{p}aA1!"))
    }

    pub(crate) async fn admin_create_user(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value> {
        only(
            body,
            &[
                "UserPoolId",
                "Username",
                "UserAttributes",
                "TemporaryPassword",
                "MessageAction",
                "DesiredDeliveryMediums",
                "ForceAliasCreation",
                "ValidationData",
                "ClientMetadata",
            ],
        )?;
        if body["ForceAliasCreation"] == true
            || !body["ValidationData"].is_null()
            || !body["ClientMetadata"].is_null()
        {
            return Err(invalid(
                "MCLE does not support ForceAliasCreation, ValidationData or ClientMetadata",
            ));
        }
        let pool = self.pool_of(ctx, body)?;
        let username = required(body, "Username")?;
        let action = body["MessageAction"].as_str();
        if !matches!(action, None | Some("RESEND" | "SUPPRESS")) {
            return Err(invalid("Invalid MessageAction"));
        }
        let mut user = if action == Some("RESEND") {
            let u = self
                .find_user(ctx, &pool, username)
                .ok_or_else(no_such_user)?;
            if u.status != UserStatus::ForceChangePassword {
                return Err(fail(
                    "UnsupportedUserStateException",
                    "Resend is only possible for a user who has not signed in.",
                ));
            }
            u
        } else {
            let given = attributes(&pool, None, &body["UserAttributes"], true)?;
            let mut u = self.new_user(ctx, &pool, username, given)?;
            let request = json!({"validationData": {}});
            let response = self
                .trigger(
                    ctx,
                    &pool,
                    ("PreSignUp", "PreSignUp_AdminCreateUser"),
                    "",
                    &u,
                    request,
                )
                .await?;
            auto_verify(&response, &mut u);
            u
        };
        let password = match body["TemporaryPassword"].as_str() {
            Some(p) => p.to_string(),
            None => self.temporary_password(&pool)?,
        };
        self.set_password(&pool, &mut user, &password)?;
        user.status = UserStatus::ForceChangePassword;
        let days = pool.settings["Policies"]["PasswordPolicy"]["TemporaryPasswordValidityDays"]
            .as_i64()
            .filter(|d| (1..=365).contains(d))
            .unwrap_or(7);
        user.password_expires = Some(self.dir.now() + days * 86400);
        if action == Some("RESEND") {
            self.save(ctx, &pool, &user)?;
        } else {
            self.dir
                .create_user(&ctx.sandbox, &pool.id, &user)
                .map_err(cognito_error)?;
        }
        if action != Some("SUPPRESS") {
            if let Some(to) = contact(&user, true) {
                let text = format!(
                    "Your username is {} and temporary password is {password}",
                    user.username
                );
                self.send(
                    ctx,
                    &pool,
                    "",
                    &user,
                    to,
                    (
                        "CustomMessage_AdminCreateUser",
                        "Your temporary password",
                        text,
                    ),
                )
                .await?;
            }
        }
        Ok(json!({"User": user_view(&user, "Attributes")}))
    }

    pub(crate) fn admin_get_user(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, user) = self.admin_user(ctx, body)?;
        let mut out = user_view(&user, "UserAttributes");
        mfa_settings(&user, &self.extra(ctx, &pool, &user), &mut out);
        Ok(out)
    }

    pub(crate) fn admin_delete_user(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, user) = self.admin_user(ctx, body)?;
        self.dir
            .delete_user(&ctx.sandbox, &pool.id, &user.username)
            .map_err(cognito_error)?;
        Ok(json!({}))
    }

    pub(crate) fn admin_set_password(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, mut user) = self.admin_user(ctx, body)?;
        self.set_password(&pool, &mut user, required(body, "Password")?)?;
        user.status = if body["Permanent"] == true {
            UserStatus::Confirmed
        } else {
            UserStatus::ForceChangePassword
        };
        self.save(ctx, &pool, &user)?;
        Ok(json!({}))
    }

    pub(crate) async fn admin_confirm(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, mut user) = self.admin_user(ctx, body)?;
        if user.status != UserStatus::Unconfirmed {
            return Err(not_authorized(format!(
                "User cannot be confirmed. Current status is {}",
                status(&user)
            )));
        }
        user.status = UserStatus::Confirmed;
        user.updated = self.dir.now();
        self.save(ctx, &pool, &user)?;
        let source = ("PostConfirmation", "PostConfirmation_ConfirmSignUp");
        self.trigger(ctx, &pool, source, "", &user, json!({}))
            .await?;
        Ok(json!({}))
    }

    pub(crate) fn admin_enable(
        &self,
        ctx: &RequestContext,
        body: &Value,
        enabled: bool,
    ) -> Result<Value> {
        let (pool, mut user) = self.admin_user(ctx, body)?;
        user.enabled = enabled;
        user.updated = self.dir.now();
        self.save(ctx, &pool, &user)?;
        if !enabled {
            self.dir.revoke_user(&ctx.sandbox, &pool.id, &user.username);
        }
        Ok(json!({}))
    }

    pub(crate) async fn admin_reset_password(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value> {
        let (pool, mut user) = self.admin_user(ctx, body)?;
        let Some((name, to)) = contact(&user, false).map(|(n, t)| (n, t.to_string())) else {
            return Err(invalid(
                "Cannot reset password for the user as there is no registered/verified email or phone_number",
            ));
        };
        user.status = UserStatus::ResetRequired;
        self.save(ctx, &pool, &user)?;
        self.send_code(
            ctx,
            &pool,
            "",
            &user,
            (name, &to),
            ("reset", "CustomMessage_ForgotPassword", RESET_TTL),
        )
        .await?;
        Ok(json!({}))
    }

    fn write_attributes(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        user: &mut User,
        new: BTreeMap<String, String>,
        admin: bool,
    ) -> Result<()> {
        self.check_new_identifiers(ctx, pool, &new, &user.username)?;
        for (k, v) in new {
            // A changed contact is no longer verified.
            if !admin
                && matches!(k.as_str(), "email" | "phone_number")
                && user.attributes.get(&k) != Some(&v)
            {
                user.attributes
                    .insert(format!("{k}_verified"), "false".into());
            }
            user.attributes.insert(k, v);
        }
        user.updated = self.dir.now();
        self.save(ctx, pool, user)
    }

    pub(crate) fn admin_update_attributes(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value> {
        let (pool, mut user) = self.admin_user(ctx, body)?;
        let new = attributes(&pool, None, &body["UserAttributes"], true)?;
        self.write_attributes(ctx, &pool, &mut user, new, true)?;
        Ok(json!({}))
    }

    pub(crate) fn admin_delete_attributes(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value> {
        let (pool, mut user) = self.admin_user(ctx, body)?;
        for name in body["UserAttributeNames"].as_array().into_iter().flatten() {
            if let Some(n) = name.as_str() {
                user.attributes.remove(n);
            }
        }
        self.save(ctx, &pool, &user)?;
        Ok(json!({}))
    }

    pub(crate) fn admin_sign_out(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, user) = self.admin_user(ctx, body)?;
        self.dir.revoke_user(&ctx.sandbox, &pool.id, &user.username);
        Ok(json!({}))
    }

    pub(crate) fn list_users(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        only(body, &["UserPoolId", "Filter", "Limit", "PaginationToken"])?;
        let pool = self.pool_of(ctx, body)?;
        let filter = match body["Filter"].as_str().filter(|f| !f.is_empty()) {
            None => None,
            Some(f) => {
                let (name, rest, prefix) = f
                    .split_once("^=")
                    .map(|(n, r)| (n, r, true))
                    .or_else(|| f.split_once('=').map(|(n, r)| (n, r, false)))
                    .ok_or_else(|| invalid("Invalid filter"))?;
                let value = rest
                    .trim()
                    .strip_prefix('"')
                    .and_then(|r| r.strip_suffix('"'))
                    .ok_or_else(|| invalid("Invalid filter"))?;
                let name = name.trim().trim_matches('"');
                const SEARCHABLE: &[&str] = &[
                    "username",
                    "email",
                    "phone_number",
                    "name",
                    "given_name",
                    "family_name",
                    "preferred_username",
                    "cognito:user_status",
                    "status",
                    "sub",
                ];
                if !SEARCHABLE.contains(&name) {
                    return Err(invalid("Filtering on this attribute is not supported"));
                }
                Some((name.to_string(), value.to_string(), prefix))
            }
        };
        let items = self
            .dir
            .users(&ctx.sandbox, &pool.id)
            .iter()
            .filter(|u| {
                let Some((name, want, prefix)) = &filter else {
                    return true;
                };
                let got = match name.as_str() {
                    "username" => Some(u.username.clone()),
                    "sub" => Some(u.id.clone()),
                    "cognito:user_status" => Some(status(u).to_string()),
                    "status" => Some(if u.enabled { "Enabled" } else { "Disabled" }.into()),
                    n => u.attributes.get(n).cloned(),
                };
                got.is_some_and(|g| {
                    if *prefix {
                        g.starts_with(want.as_str())
                    } else {
                        g == *want
                    }
                })
            })
            .map(|u| user_view(u, "Attributes"))
            .collect();
        Ok(pools::paged(
            "Users",
            items,
            body,
            "Limit",
            "PaginationToken",
        ))
    }

    /// The client of a public call, after checking its `SecretHash`.
    pub(crate) fn public_client(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<(Pool, Client)> {
        let (pool, client) = self.client(ctx, required(body, "ClientId")?)?;
        let username = body["Username"].as_str().unwrap_or_default();
        crate::auth::check_secret_hash(&client, &[username], body["SecretHash"].as_str())?;
        Ok((pool, client))
    }

    pub(crate) async fn sign_up(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        only(
            body,
            &[
                "ClientId",
                "SecretHash",
                "Username",
                "Password",
                "UserAttributes",
                "ValidationData",
                "ClientMetadata",
                "UserContextData",
                "AnalyticsMetadata",
            ],
        )?;
        let (pool, client) = self.public_client(ctx, body)?;
        if pool.settings["AdminCreateUserConfig"]["AllowAdminCreateUserOnly"] == true {
            return Err(not_authorized("SignUp is not permitted for this user pool"));
        }
        let username = required(body, "Username")?;
        let password = required(body, "Password")?;
        let given = attributes(&pool, Some(&client), &body["UserAttributes"], false)?;
        let mut user = self.new_user(ctx, &pool, username, given)?;
        for a in pool.settings["Schema"].as_array().into_iter().flatten() {
            let name = a["Name"].as_str().unwrap_or_default();
            if a["Required"] == true && name != "sub" && !user.attributes.contains_key(name) {
                return Err(invalid(format!(
                    "Attributes did not conform to the schema: {name}: The attribute is required"
                )));
            }
        }
        self.set_password(&pool, &mut user, password)?;
        let request = json!({"validationData": pairs(&body["ValidationData"]),
            "clientMetadata": body["ClientMetadata"]});
        let response = self
            .trigger(
                ctx,
                &pool,
                ("PreSignUp", "PreSignUp_SignUp"),
                &client.id,
                &user,
                request,
            )
            .await?;
        auto_verify(&response, &mut user);
        let confirmed = response["autoConfirmUser"] == true;
        if confirmed {
            user.status = UserStatus::Confirmed;
        }
        self.dir
            .create_user(&ctx.sandbox, &pool.id, &user)
            .map_err(cognito_error)?;
        let mut out = json!({"UserConfirmed": confirmed, "UserSub": user.id});
        if confirmed {
            let source = ("PostConfirmation", "PostConfirmation_ConfirmSignUp");
            self.trigger(ctx, &pool, source, &client.id, &user, json!({}))
                .await?;
        } else if let Some(to) = verification_target(&pool, &user) {
            out["CodeDeliveryDetails"] = self
                .send_code(
                    ctx,
                    &pool,
                    &client.id,
                    &user,
                    (to.0, &to.1),
                    ("confirm", "CustomMessage_SignUp", CONFIRM_TTL),
                )
                .await?;
        }
        Ok(out)
    }

    /// The user of a public call, or what the client may learn about their absence.
    fn named_user(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        client: &Client,
        body: &Value,
        hidden: CloudError,
    ) -> Result<User> {
        self.find_user(ctx, pool, required(body, "Username")?)
            .ok_or_else(|| {
                if hides_users(client) {
                    hidden
                } else {
                    no_such_user()
                }
            })
    }

    pub(crate) async fn confirm_sign_up(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value> {
        let (pool, client) = self.public_client(ctx, body)?;
        let code = required(body, "ConfirmationCode")?;
        let mismatch = cognito_error(mcle_engine_directory::DirectoryError::CodeMismatch);
        let mut user = self.named_user(ctx, &pool, &client, body, mismatch)?;
        if user.status != UserStatus::Unconfirmed {
            return Err(not_authorized(format!(
                "User cannot be confirmed. Current status is {}",
                status(&user)
            )));
        }
        self.dir
            .redeem_code(&ctx.sandbox, &pool.id, &user.username, "confirm", code)
            .map_err(cognito_error)?;
        user.status = UserStatus::Confirmed;
        if let Some((name, _)) = verification_target(&pool, &user) {
            user.attributes
                .insert(format!("{name}_verified"), "true".into());
        }
        user.updated = self.dir.now();
        self.save(ctx, &pool, &user)?;
        let source = ("PostConfirmation", "PostConfirmation_ConfirmSignUp");
        self.trigger(ctx, &pool, source, &client.id, &user, json!({}))
            .await?;
        Ok(json!({}))
    }

    pub(crate) async fn resend_code(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, client) = self.public_client(ctx, body)?;
        let fake = json!({"CodeDeliveryDetails": delivery("email", required(body, "Username")?)});
        let found = self.find_user(ctx, &pool, required(body, "Username")?);
        let Some(user) = found else {
            return if hides_users(&client) {
                Ok(fake)
            } else {
                Err(no_such_user())
            };
        };
        if user.status != UserStatus::Unconfirmed {
            return Err(invalid("User is already confirmed."));
        }
        let Some(to) = verification_target(&pool, &user) else {
            return Err(invalid(
                "Cannot resend codes. Auto verification not turned on.",
            ));
        };
        let details = self
            .send_code(
                ctx,
                &pool,
                &client.id,
                &user,
                (to.0, &to.1),
                ("confirm", "CustomMessage_ResendCode", CONFIRM_TTL),
            )
            .await?;
        Ok(json!({ "CodeDeliveryDetails": details }))
    }

    pub(crate) async fn forgot_password(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value> {
        let (pool, client) = self.public_client(ctx, body)?;
        let name = required(body, "Username")?;
        let found = self.find_user(ctx, &pool, name).filter(|u| u.enabled);
        let Some(user) = found else {
            return if hides_users(&client) {
                Ok(json!({"CodeDeliveryDetails": delivery("email", name)}))
            } else {
                Err(no_such_user())
            };
        };
        let Some((attribute, to)) = contact(&user, false).map(|(n, t)| (n, t.to_string())) else {
            return Err(invalid(
                "Cannot reset password for the user as there is no registered/verified email or phone_number",
            ));
        };
        let details = self
            .send_code(
                ctx,
                &pool,
                &client.id,
                &user,
                (attribute, &to),
                ("reset", "CustomMessage_ForgotPassword", RESET_TTL),
            )
            .await?;
        Ok(json!({ "CodeDeliveryDetails": details }))
    }

    pub(crate) async fn confirm_forgot_password(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value> {
        let (pool, client) = self.public_client(ctx, body)?;
        let code = required(body, "ConfirmationCode")?;
        let password = required(body, "Password")?;
        let mismatch = cognito_error(mcle_engine_directory::DirectoryError::CodeMismatch);
        let mut user = self.named_user(ctx, &pool, &client, body, mismatch)?;
        // The password is checked first, so a refused one leaves the code usable.
        pool.policy.check(password).map_err(cognito_error)?;
        self.dir
            .redeem_code(&ctx.sandbox, &pool.id, &user.username, "reset", code)
            .map_err(cognito_error)?;
        self.set_password(&pool, &mut user, password)?;
        user.status = UserStatus::Confirmed;
        self.save(ctx, &pool, &user)?;
        self.dir.revoke_user(&ctx.sandbox, &pool.id, &user.username);
        let source = ("PostConfirmation", "PostConfirmation_ConfirmForgotPassword");
        self.trigger(ctx, &pool, source, &client.id, &user, json!({}))
            .await?;
        Ok(json!({}))
    }

    pub(crate) fn get_user(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, user, claims) = self.token_user(ctx, body)?;
        let readable = claims["client_id"]
            .as_str()
            .and_then(|id| self.dir.client(&ctx.sandbox, id).ok())
            .and_then(|c| c.settings["ReadAttributes"].as_array().cloned())
            .filter(|r| !r.is_empty());
        let attributes: Vec<Value> = attribute_list(&user)
            .into_iter()
            .filter(|a| {
                a["Name"] == "sub" || readable.as_ref().is_none_or(|r| r.contains(&a["Name"]))
            })
            .collect();
        let mut out = json!({"Username": user.username, "UserAttributes": attributes});
        mfa_settings(&user, &self.extra(ctx, &pool, &user), &mut out);
        Ok(out)
    }

    pub(crate) fn change_password(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, mut user, _) = self.token_user(ctx, body)?;
        let previous = body["PreviousPassword"].as_str().unwrap_or_default();
        if !user.password.as_ref().is_some_and(|h| h.verify(previous)) {
            return Err(bad_credentials());
        }
        self.set_password(&pool, &mut user, required(body, "ProposedPassword")?)?;
        self.save(ctx, &pool, &user)?;
        Ok(json!({}))
    }

    pub(crate) fn update_attributes(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, mut user, claims) = self.token_user(ctx, body)?;
        let client = claims["client_id"]
            .as_str()
            .and_then(|id| self.dir.client(&ctx.sandbox, id).ok());
        let new = attributes(&pool, client.as_ref(), &body["UserAttributes"], false)?;
        if new
            .keys()
            .any(|k| declared(&pool, k).is_some_and(|d| d["Mutable"] == false))
        {
            return Err(invalid("Cannot modify an immutable attribute"));
        }
        self.write_attributes(ctx, &pool, &mut user, new, false)?;
        Ok(json!({}))
    }

    pub(crate) fn delete_attributes(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, mut user, _) = self.token_user(ctx, body)?;
        let names = body["UserAttributeNames"]
            .as_array()
            .ok_or_else(|| invalid("UserAttributeNames is required"))?;
        for name in names.iter().filter_map(Value::as_str) {
            let declared = declared(&pool, name);
            if name == "sub"
                || declared.is_some_and(|d| d["Mutable"] == false || d["Required"] == true)
            {
                return Err(invalid(format!("Cannot delete the attribute {name}")));
            }
            user.attributes.remove(name);
        }
        self.save(ctx, &pool, &user)?;
        Ok(json!({}))
    }

    pub(crate) fn delete_user(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, user, _) = self.token_user(ctx, body)?;
        self.dir
            .delete_user(&ctx.sandbox, &pool.id, &user.username)
            .map_err(cognito_error)?;
        Ok(json!({}))
    }

    pub(crate) fn global_sign_out(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let (pool, user, _) = self.token_user(ctx, body)?;
        self.dir.revoke_user(&ctx.sandbox, &pool.id, &user.username);
        Ok(json!({}))
    }
}

pub fn hides_users(client: &Client) -> bool {
    client.settings["PreventUserExistenceErrors"] == "ENABLED"
}

/// Where a sign-up code goes: the pool's auto-verified attribute the user has.
fn verification_target(pool: &Pool, user: &User) -> Option<(&'static str, String)> {
    ["phone_number", "email"]
        .into_iter()
        .filter(|a| uses(pool, "AutoVerifiedAttributes", a))
        .find_map(|a| user.attributes.get(a).map(|v| (a, v.clone())))
}

fn auto_verify(response: &Value, user: &mut User) {
    for (flag, name) in [
        ("autoVerifyEmail", "email"),
        ("autoVerifyPhone", "phone_number"),
    ] {
        if response[flag] == true && user.attributes.contains_key(name) {
            user.attributes
                .insert(format!("{name}_verified"), "true".into());
        }
    }
}

/// `[{Name, Value}]` as an object.
fn pairs(list: &Value) -> Value {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| Some((a["Name"].as_str()?.to_string(), a["Value"].clone())))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn mfa_settings(user: &User, extra: &Extra, out: &mut Value) {
    let enabled = crate::auth::enabled_factors(user, extra);
    if let Some(first) = enabled.first() {
        out["UserMFASettingList"] = json!(enabled);
        let preferred = extra.preferred_mfa.as_deref();
        if preferred.is_some() || enabled.len() == 1 {
            out["PreferredMfaSetting"] = json!(preferred.unwrap_or(first));
        }
    }
}
