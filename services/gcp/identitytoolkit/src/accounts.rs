//! Accounts: the calls a signed-in user makes about themself, and the admin calls about anyone.

use crate::tokens::{valid_since, verified, RESERVED};
use crate::{directory, fail, IdentityToolkit, Result};
use mcle_engine_directory::{PasswordHash, PasswordPolicy, User, UserStatus};
use mcle_engine_mail::{Channel, Limits, Outbound, Outcome, MAX_MESSAGE};
use mcle_sdk::{OpInput, RequestContext, Store};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Unspent out-of-band codes, listed by the emulator's `oobCodes` route.
pub const OOB: &str = "identitytoolkit-oob";
const OOB_GRANT: &str = "oob";
const OOB_SECS: i64 = 3600;
const PAGE: usize = 1000;
const MAX_CUSTOM_CLAIMS: usize = 1000;

const MIN_PASSWORD: PasswordPolicy = PasswordPolicy {
    min_length: 6,
    lowercase: false,
    uppercase: false,
    numbers: false,
    symbols: false,
};

pub fn pool(project: &str) -> String {
    format!("firebase:{project}")
}

/// Refuses every member an operation does not implement.
fn only(body: &Value, allowed: &[&str]) -> Result<()> {
    match body
        .as_object()
        .into_iter()
        .flatten()
        .find(|(k, _)| !allowed.contains(&k.as_str()))
    {
        Some((k, _)) => Err(fail(&format!(
            "OPERATION_NOT_ALLOWED : {k} is not supported"
        ))),
        None => Ok(()),
    }
}

fn email(value: &Value) -> Result<String> {
    let e = value.as_str().ok_or_else(|| fail("MISSING_EMAIL"))?;
    let (local, domain) = e.split_once('@').ok_or_else(|| fail("INVALID_EMAIL"))?;
    if local.is_empty()
        || domain.is_empty()
        || e.len() > 256
        || e.chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == ',')
    {
        return Err(fail("INVALID_EMAIL"));
    }
    Ok(e.to_lowercase())
}

fn set_password(user: &mut User, value: &Value) -> Result<()> {
    let password = value.as_str().ok_or_else(|| fail("MISSING_PASSWORD"))?;
    MIN_PASSWORD
        .check(password)
        .map_err(|_| fail("WEAK_PASSWORD : Password should be at least 6 characters"))?;
    user.password = Some(PasswordHash::new(password).map_err(directory)?);
    Ok(())
}

fn blank(id: String, now: i64) -> User {
    User {
        username: id.clone(),
        id,
        attributes: BTreeMap::new(),
        password: None,
        srp: None,
        status: UserStatus::Confirmed,
        password_expires: None,
        enabled: true,
        groups: BTreeSet::new(),
        totp: None,
        totp_pending: None,
        mfa_enabled: false,
        created: now,
        updated: now,
    }
}

/// The `users[]` entry of a lookup.
fn info(user: &User) -> Value {
    let attr = |k: &str| user.attributes.get(k);
    let mut providers = Vec::new();
    if let (Some(e), true) = (attr("email"), user.password.is_some()) {
        providers.push(json!({"providerId": "password", "federatedId": e, "email": e, "rawId": e}));
    }
    let mut out = json!({
        "localId": user.id,
        "emailVerified": verified(user),
        "disabled": !user.enabled,
        "createdAt": (user.created * 1000).to_string(),
        "validSince": valid_since(user).to_string(),
        "providerUserInfo": providers,
    });
    for k in [
        "email",
        "displayName",
        "photoUrl",
        "phoneNumber",
        "customAttributes",
        "lastLoginAt",
    ] {
        if let Some(v) = attr(k) {
            out[k] = json!(v);
        }
    }
    out
}

impl IdentityToolkit {
    fn users(&self, ctx: &RequestContext, project: &str) -> Vec<User> {
        self.dir.users(&ctx.sandbox, &pool(project))
    }

    fn by_email(&self, ctx: &RequestContext, project: &str, email: &str) -> Option<User> {
        self.users(ctx, project)
            .into_iter()
            .find(|u| u.attributes.get("email").is_some_and(|e| e == email))
    }

    fn save(&self, ctx: &RequestContext, project: &str, user: &mut User) -> Result<()> {
        user.updated = self.dir.now();
        self.dir
            .save_user(&ctx.sandbox, &pool(project), user)
            .map_err(directory)
    }

    fn set_email(
        &self,
        ctx: &RequestContext,
        project: &str,
        user: &mut User,
        value: &Value,
    ) -> Result<()> {
        let new = email(value)?;
        if self
            .by_email(ctx, project, &new)
            .is_some_and(|u| u.id != user.id)
        {
            return Err(fail("EMAIL_EXISTS"));
        }
        if user.attributes.insert("email".into(), new.clone()) != Some(new) {
            user.attributes.remove("emailVerified");
        }
        Ok(())
    }

    /// Ends every session started before now.
    fn revoke(&self, ctx: &RequestContext, project: &str, user: &mut User) {
        self.dir.revoke_user(&ctx.sandbox, &pool(project), &user.id);
        user.attributes
            .insert("validSince".into(), self.dir.now().to_string());
    }

    fn signed_in_response(
        &self,
        ctx: &RequestContext,
        project: &str,
        user: &mut User,
        provider: &str,
    ) -> Result<Value> {
        user.attributes
            .insert("lastLoginAt".into(), (self.dir.now() * 1000).to_string());
        self.save(ctx, project, user)?;
        let mut out = self.session(ctx, project, user, provider, self.dir.now())?;
        if let Some(e) = user.attributes.get("email") {
            out["email"] = json!(e);
        }
        Ok(out)
    }

    pub(crate) fn sign_up(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
    ) -> Result<Value> {
        only(
            body,
            &[
                "email",
                "password",
                "displayName",
                "returnSecureToken",
                "targetProjectId",
                "clientType",
            ],
        )?;
        let mut user = blank(self.host.ids.hex(28), self.dir.now());
        let anonymous = body["email"].is_null() && body["password"].is_null();
        if !anonymous {
            self.set_email(ctx, project, &mut user, &body["email"])?;
            set_password(&mut user, &body["password"])?;
        }
        if let Some(name) = body["displayName"].as_str() {
            user.attributes
                .insert("displayName".into(), name.to_string());
        }
        self.dir
            .create_user(&ctx.sandbox, &pool(project), &user)
            .map_err(directory)?;
        let provider = if anonymous { "anonymous" } else { "password" };
        self.signed_in_response(ctx, project, &mut user, provider)
    }

    pub(crate) fn sign_in(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
    ) -> Result<Value> {
        only(
            body,
            &[
                "email",
                "password",
                "returnSecureToken",
                "targetProjectId",
                "clientType",
            ],
        )?;
        // One answer for an unknown address and a wrong password, as projects with email
        // enumeration protection give.
        let refused = || fail("INVALID_LOGIN_CREDENTIALS");
        let email = email(&body["email"])?;
        let password = body["password"]
            .as_str()
            .ok_or_else(|| fail("MISSING_PASSWORD"))?;
        let mut user = self.by_email(ctx, project, &email).ok_or_else(refused)?;
        if !user.password.as_ref().is_some_and(|h| h.verify(password)) {
            return Err(refused());
        }
        if !user.enabled {
            return Err(fail("USER_DISABLED"));
        }
        let mut out = self.signed_in_response(ctx, project, &mut user, "password")?;
        out["registered"] = json!(true);
        if let Some(n) = user.attributes.get("displayName") {
            out["displayName"] = json!(n);
        }
        Ok(out)
    }

    pub(crate) fn lookup_self(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
    ) -> Result<Value> {
        only(body, &["idToken", "targetProjectId"])?;
        let (user, ..) = self.signed_in(ctx, project, body)?;
        Ok(json!({"users": [info(&user)]}))
    }

    /// A profile change by the signed-in user, or an emailed code being applied.
    pub(crate) fn update_self(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
    ) -> Result<Value> {
        only(
            body,
            &[
                "idToken",
                "oobCode",
                "email",
                "password",
                "displayName",
                "photoUrl",
                "deleteAttribute",
                "returnSecureToken",
                "targetProjectId",
            ],
        )?;
        if !body["oobCode"].is_null() {
            only(body, &["oobCode", "targetProjectId"])?;
            let mut user = self.redeem(ctx, project, &body["oobCode"], "VERIFY_EMAIL")?;
            user.attributes
                .insert("emailVerified".into(), "true".into());
            self.save(ctx, project, &mut user)?;
            return Ok(info(&user));
        }
        typed(body)?;
        let (mut user, provider, auth_time) = self.signed_in(ctx, project, body)?;
        if !body["email"].is_null() {
            self.set_email(ctx, project, &mut user, &body["email"])?;
        }
        let new_password = !body["password"].is_null();
        if new_password {
            set_password(&mut user, &body["password"])?;
            self.revoke(ctx, project, &mut user);
        }
        for k in ["displayName", "photoUrl"] {
            if let Some(v) = body[k].as_str() {
                user.attributes.insert(k.into(), v.to_string());
            }
        }
        delete_attributes(&mut user, &body["deleteAttribute"])?;
        self.save(ctx, project, &mut user)?;
        let mut out = info(&user);
        if body["returnSecureToken"] == true || new_password {
            let provider = if user.password.is_some() {
                "password"
            } else {
                &provider
            };
            let session = self.session(ctx, project, &user, provider, auth_time)?;
            for k in ["idToken", "refreshToken", "expiresIn"] {
                out[k] = session[k].clone();
            }
        }
        Ok(out)
    }

    pub(crate) fn delete_self(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
    ) -> Result<Value> {
        only(body, &["idToken", "targetProjectId"])?;
        let (user, ..) = self.signed_in(ctx, project, body)?;
        self.dir
            .delete_user(&ctx.sandbox, &pool(project), &user.id)
            .map_err(directory)?;
        Ok(json!({}))
    }

    /// The user an unspent code of `kind` was sent to; the code is spent.
    fn redeem(
        &self,
        ctx: &RequestContext,
        project: &str,
        code: &Value,
        kind: &str,
    ) -> Result<User> {
        let invalid = || fail("INVALID_OOB_CODE");
        let code = code.as_str().ok_or_else(invalid)?;
        let grant = self
            .dir
            .grant(&ctx.sandbox, &pool(project), OOB_GRANT, code)
            .filter(|g| g.data["kind"] == kind)
            .ok_or_else(invalid)?;
        self.dir
            .take_grant(&ctx.sandbox, &pool(project), OOB_GRANT, code)
            .ok_or_else(invalid)?;
        self.forget_oob(ctx, project, code);
        let user = self
            .dir
            .user(&ctx.sandbox, &pool(project), &grant.username)
            .map_err(|_| invalid())?;
        // A code sent to an address the account has left no longer speaks for it.
        if user.attributes.get("email").map(String::as_str) != grant.data["email"].as_str() {
            return Err(invalid());
        }
        Ok(user)
    }

    fn forget_oob(&self, ctx: &RequestContext, project: &str, code: &str) {
        let store = Store::<Value>::new(self.host.state.clone(), OOB);
        for (k, v) in store.list(&ctx.sandbox, &format!("{project}/")) {
            if v["oobCode"] == code {
                store.delete(&ctx.sandbox, &k);
            }
        }
    }

    /// Emails a verification or reset code. Only an admin may have the link returned: handing it
    /// to an anonymous caller would hand them the account.
    pub(crate) fn send_oob(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
        admin: bool,
    ) -> Result<Value> {
        let mut allowed = vec![
            "requestType",
            "email",
            "idToken",
            "targetProjectId",
            "clientType",
        ];
        if admin {
            allowed.push("returnOobLink");
        }
        only(body, &allowed)?;
        let kind = body["requestType"]
            .as_str()
            .filter(|k| ["PASSWORD_RESET", "VERIFY_EMAIL"].contains(k))
            .ok_or_else(|| fail("OPERATION_NOT_ALLOWED : requestType is not supported"))?;
        let user = if kind == "VERIFY_EMAIL" && !admin {
            self.signed_in(ctx, project, body)?.0
        } else {
            let email = email(&body["email"])?;
            match self.by_email(ctx, project, &email) {
                Some(u) => u,
                None if admin => return Err(fail("EMAIL_NOT_FOUND")),
                // Enumeration protection: an unknown address is answered like a known one.
                None => return Ok(json!({ "email": email })),
            }
        };
        let to = user
            .attributes
            .get("email")
            .cloned()
            .ok_or_else(|| fail("EMAIL_NOT_FOUND"))?;
        let code = self
            .dir
            .issue_grant(
                &ctx.sandbox,
                &pool(project),
                OOB_GRANT,
                &user.id,
                json!({"kind": kind, "email": to}),
                OOB_SECS,
            )
            .map_err(directory)?;
        let mode = if kind == "PASSWORD_RESET" {
            "resetPassword"
        } else {
            "verifyEmail"
        };
        let link =
            format!("https://{project}.firebaseapp.com/__/auth/action?mode={mode}&oobCode={code}");
        Store::new(self.host.state.clone(), OOB).put(
            &ctx.sandbox,
            &format!("{project}/{}", self.host.ids.uuid()),
            &json!({"email": to, "requestType": kind, "oobCode": code, "oobLink": link}),
        )?;
        if body["returnOobLink"] == true {
            return Ok(json!({"email": to, "oobLink": link, "oobCode": code}));
        }
        let message = Outbound {
            channel: Channel::Email,
            from: format!("noreply@{project}.firebaseapp.com"),
            to: vec![to.clone()],
            subject: Some(if kind == "PASSWORD_RESET" {
                "Reset your password".into()
            } else {
                "Verify your email".into()
            }),
            text: Some(format!("Follow this link:\n{link}\n")),
            ..Default::default()
        };
        self.mail
            .send(
                &ctx.sandbox,
                &ctx.scope,
                "identitytoolkit",
                self.host.ids.uuid().to_string(),
                message,
                Limits {
                    recipients: 1,
                    bytes: MAX_MESSAGE,
                },
                &|_| Outcome::Delivered,
            )
            .map_err(|_| fail("INTERNAL_ERROR : the message could not be captured"))?;
        Ok(json!({ "email": to }))
    }

    pub(crate) fn reset_password(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
    ) -> Result<Value> {
        only(
            body,
            &["oobCode", "newPassword", "targetProjectId", "clientType"],
        )?;
        if body["newPassword"].is_null() {
            // Checking a code without spending it.
            let grant = body["oobCode"]
                .as_str()
                .and_then(|c| self.dir.grant(&ctx.sandbox, &pool(project), OOB_GRANT, c))
                .ok_or_else(|| fail("INVALID_OOB_CODE"))?;
            return Ok(json!({"email": grant.data["email"], "requestType": grant.data["kind"]}));
        }
        // Checked before the code is spent, so a refused password leaves it usable.
        let mut scratch = blank(String::new(), 0);
        set_password(&mut scratch, &body["newPassword"])?;
        let mut user = self.redeem(ctx, project, &body["oobCode"], "PASSWORD_RESET")?;
        user.password = scratch.password;
        user.attributes
            .insert("emailVerified".into(), "true".into());
        self.revoke(ctx, project, &mut user);
        self.save(ctx, project, &mut user)?;
        Ok(json!({"email": user.attributes.get("email"), "requestType": "PASSWORD_RESET"}))
    }

    /// The fields an admin may set, on a new account (`disabled`) or an old one (`disableUser`).
    fn apply(
        &self,
        ctx: &RequestContext,
        project: &str,
        user: &mut User,
        body: &Value,
    ) -> Result<()> {
        typed(body)?;
        if !body["email"].is_null() {
            self.set_email(ctx, project, user, &body["email"])?;
        }
        if !body["password"].is_null() {
            set_password(user, &body["password"])?;
            self.revoke(ctx, project, user);
        }
        for k in ["displayName", "photoUrl", "phoneNumber"] {
            if let Some(v) = body[k].as_str() {
                user.attributes.insert(k.into(), v.to_string());
            }
        }
        if let Some(v) = body["emailVerified"].as_bool() {
            user.attributes
                .insert("emailVerified".into(), v.to_string());
        }
        if let Some(v) = body["disabled"].as_bool().or(body["disableUser"].as_bool()) {
            user.enabled = !v;
        }
        if let Some(claims) = body["customAttributes"].as_str() {
            let parsed: serde_json::Map<String, Value> =
                serde_json::from_str(claims).map_err(|_| fail("INVALID_CLAIMS"))?;
            if claims.len() > MAX_CUSTOM_CLAIMS {
                return Err(fail("CLAIMS_TOO_LARGE"));
            }
            if parsed.keys().any(|k| RESERVED.contains(&k.as_str())) {
                return Err(fail("FORBIDDEN_CLAIM"));
            }
            user.attributes
                .insert("customAttributes".into(), claims.to_string());
        }
        // An int64, which the Admin SDK sends as a number and others as a string.
        let since = &body["validSince"];
        if !since.is_null() {
            let since = since
                .as_i64()
                .or_else(|| since.as_str()?.parse().ok())
                .ok_or_else(|| fail("INVALID_DURATION"))?;
            user.attributes
                .insert("validSince".into(), since.to_string());
        }
        Ok(())
    }

    pub(crate) fn admin_create(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
    ) -> Result<Value> {
        only(
            body,
            &[
                "localId",
                "email",
                "password",
                "displayName",
                "photoUrl",
                "phoneNumber",
                "emailVerified",
                "disabled",
                "targetProjectId",
            ],
        )?;
        let id = match body["localId"].as_str() {
            Some(id) if (1..=128).contains(&id.len()) && !id.contains(['/', '\n']) => {
                id.to_string()
            }
            Some(_) => return Err(fail("INVALID_LOCAL_ID")),
            None => self.host.ids.hex(28),
        };
        let mut user = blank(id, self.dir.now());
        self.apply(ctx, project, &mut user, body)?;
        // A new account has no sessions to end.
        user.attributes.remove("validSince");
        self.dir
            .create_user(&ctx.sandbox, &pool(project), &user)
            .map_err(directory)?;
        Ok(json!({"localId": user.id, "email": user.attributes.get("email")}))
    }

    fn account(&self, ctx: &RequestContext, project: &str, id: &Value) -> Result<User> {
        let id = id.as_str().ok_or_else(|| fail("MISSING_LOCAL_ID"))?;
        self.dir
            .user(&ctx.sandbox, &pool(project), id)
            .map_err(directory)
    }

    pub(crate) fn admin_lookup(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
    ) -> Result<Value> {
        only(body, &["localId", "email", "targetProjectId"])?;
        let wanted = |k: &str| -> BTreeSet<String> {
            body[k]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        };
        let ids = wanted("localId");
        let emails: BTreeSet<String> = wanted("email").iter().map(|e| e.to_lowercase()).collect();
        let found: Vec<Value> = self
            .users(ctx, project)
            .iter()
            .filter(|u| {
                ids.contains(&u.id)
                    || u.attributes
                        .get("email")
                        .is_some_and(|e| emails.contains(e))
            })
            .map(info)
            .collect();
        Ok(if found.is_empty() {
            json!({})
        } else {
            json!({ "users": found })
        })
    }

    pub(crate) fn admin_update(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
    ) -> Result<Value> {
        only(
            body,
            &[
                "localId",
                "email",
                "password",
                "displayName",
                "photoUrl",
                "phoneNumber",
                "emailVerified",
                "disableUser",
                "customAttributes",
                "validSince",
                "deleteAttribute",
                "deleteProvider",
                "targetProjectId",
            ],
        )?;
        let mut user = self.account(ctx, project, &body["localId"])?;
        self.apply(ctx, project, &mut user, body)?;
        delete_attributes(&mut user, &body["deleteAttribute"])?;
        for p in body["deleteProvider"].as_array().into_iter().flatten() {
            match p.as_str() {
                Some("phone") => user.attributes.remove("phoneNumber"),
                _ => return Err(fail("OPERATION_NOT_ALLOWED : deleteProvider")),
            };
        }
        self.save(ctx, project, &mut user)?;
        Ok(json!({"localId": user.id}))
    }

    pub(crate) fn admin_delete(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
    ) -> Result<Value> {
        only(body, &["localId", "targetProjectId"])?;
        let user = self.account(ctx, project, &body["localId"])?;
        self.dir
            .delete_user(&ctx.sandbox, &pool(project), &user.id)
            .map_err(directory)?;
        Ok(json!({}))
    }

    pub(crate) fn batch_get(
        &self,
        ctx: &RequestContext,
        project: &str,
        input: &OpInput,
    ) -> Result<Value> {
        let limit = input
            .query("maxResults")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(20)
            .clamp(1, PAGE);
        // Accounts are listed by id; the token is the last id of the previous page.
        let after = input.query("nextPageToken").unwrap_or("");
        let mut rest: Vec<User> = self
            .users(ctx, project)
            .into_iter()
            .filter(|u| u.id.as_str() > after)
            .collect();
        let more = rest.len() > limit;
        rest.truncate(limit);
        let mut out = json!({"users": rest.iter().map(info).collect::<Vec<_>>()});
        if let (true, Some(last)) = (more, rest.last()) {
            out["nextPageToken"] = json!(last.id);
        }
        Ok(out)
    }

    pub(crate) fn batch_delete(
        &self,
        ctx: &RequestContext,
        project: &str,
        body: &Value,
    ) -> Result<Value> {
        only(body, &["localIds", "force", "targetProjectId"])?;
        let ids = body["localIds"]
            .as_array()
            .filter(|a| a.len() <= PAGE)
            .ok_or_else(|| fail("LOCAL_ID_LIST_EXCEEDS_LIMIT"))?;
        let mut errors = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            let Ok(user) = self.account(ctx, project, id) else {
                continue;
            };
            if body["force"] != true && user.enabled {
                errors.push(json!({"index": i, "localId": user.id,
                    "message": "NOT_DISABLED : Disable the account before batch deletion."}));
                continue;
            }
            self.dir
                .delete_user(&ctx.sandbox, &pool(project), &user.id)
                .map_err(directory)?;
        }
        Ok(if errors.is_empty() {
            json!({})
        } else {
            json!({ "errors": errors })
        })
    }

    pub(crate) fn clear(&self, ctx: &RequestContext, project: &str) -> Result<Value> {
        for user in self.users(ctx, project) {
            self.dir
                .delete_user(&ctx.sandbox, &pool(project), &user.id)
                .map_err(directory)?;
        }
        let store = Store::<Value>::new(self.host.state.clone(), OOB);
        for (k, _) in store.list(&ctx.sandbox, &format!("{project}/")) {
            store.delete(&ctx.sandbox, &k);
        }
        Ok(json!({}))
    }
}

/// A member of the wrong type is refused rather than passed over.
fn typed(body: &Value) -> Result<()> {
    let wrong = |k: &str, ok: fn(&Value) -> bool| !body[k].is_null() && !ok(&body[k]);
    let strings = ["displayName", "photoUrl", "phoneNumber", "customAttributes"];
    let flags = [
        "emailVerified",
        "disabled",
        "disableUser",
        "returnSecureToken",
    ];
    if strings.iter().any(|k| wrong(k, Value::is_string))
        || flags.iter().any(|k| wrong(k, Value::is_boolean))
        || ["deleteAttribute", "deleteProvider"]
            .iter()
            .any(|k| wrong(k, Value::is_array))
    {
        return Err(fail("INVALID_ARGUMENT"));
    }
    Ok(())
}

fn delete_attributes(user: &mut User, names: &Value) -> Result<()> {
    for name in names.as_array().into_iter().flatten() {
        let key = match name.as_str() {
            Some("DISPLAY_NAME") => "displayName",
            Some("PHOTO_URL") => "photoUrl",
            _ => return Err(fail("OPERATION_NOT_ALLOWED : deleteAttribute")),
        };
        user.attributes.remove(key);
    }
    Ok(())
}
