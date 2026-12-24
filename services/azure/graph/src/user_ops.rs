//! Users, groups and membership.

use crate::{bad, created, exists, flag, gen, internal, not_found, only, page, param, text};
use crate::{Call, Graph, Result};
use mcle_cloud_azure::apps;
use mcle_engine_directory::{Group, PasswordHash, User, UserStatus};
use mcle_sdk::{CloudError, OpId, OpOutput};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const TEXT_ATTRIBUTES: &[&str] = &[
    "displayName",
    "userPrincipalName",
    "mailNickname",
    "mail",
    "givenName",
    "surname",
    "jobTitle",
];
const USER_MEMBERS: &[&str] = &[
    "accountEnabled",
    "passwordProfile",
    "displayName",
    "userPrincipalName",
    "mailNickname",
    "mail",
    "givenName",
    "surname",
    "jobTitle",
];
const GROUP_MEMBERS: &[&str] = &[
    "displayName",
    "description",
    "mailEnabled",
    "mailNickname",
    "securityEnabled",
];

/// Entra's default: at least eight characters from three of the four classes.
fn password(value: &str) -> Result<()> {
    let classes = [
        value.chars().any(|c| c.is_ascii_lowercase()),
        value.chars().any(|c| c.is_ascii_uppercase()),
        value.chars().any(|c| c.is_ascii_digit()),
        value.chars().any(|c| !c.is_ascii_alphanumeric()),
    ];
    if (8..=256).contains(&value.len()) && classes.iter().filter(|c| **c).count() >= 3 {
        Ok(())
    } else {
        Err(bad(
            "The specified password does not comply with password complexity requirements.",
        ))
    }
}

fn user_view(user: &User) -> Value {
    let mut out: Map<String, Value> = user
        .attributes
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    out.insert("id".into(), json!(user.id));
    out.insert("accountEnabled".into(), json!(user.enabled));
    Value::Object(out)
}

fn group_view(group: &Group) -> Value {
    let mut out: Value = group
        .description
        .as_deref()
        .and_then(|d| serde_json::from_str(d).ok())
        .unwrap_or_else(|| json!({}));
    out["id"] = json!(group.name);
    out
}

impl Graph {
    fn all_users(&self, call: &Call<'_>) -> Vec<User> {
        self.dir.users(&call.ctx.sandbox, &apps::pool(&call.tenant))
    }

    /// A user by object id or user principal name.
    fn user(&self, call: &Call<'_>, key: &str) -> Result<User> {
        self.all_users(call)
            .into_iter()
            .find(|u| {
                u.id == key
                    || u.attributes
                        .get("userPrincipalName")
                        .is_some_and(|n| n.eq_ignore_ascii_case(key))
            })
            .ok_or_else(|| not_found(key))
    }

    fn apply_user(&self, call: &Call<'_>, user: &mut User, body: &Value) -> Result<()> {
        only(body, USER_MEMBERS)?;
        for k in TEXT_ATTRIBUTES {
            if !body[k].is_null() {
                user.attributes.insert((*k).into(), text(body, k)?.into());
            }
        }
        if !body["userPrincipalName"].is_null() {
            let name = text(body, "userPrincipalName")?;
            if !name.contains('@') || name.contains(char::is_whitespace) {
                return Err(bad("Invalid userPrincipalName."));
            }
            if self.user(call, name).is_ok_and(|other| other.id != user.id) {
                return Err(exists("Another object with the same value for property userPrincipalName already exists."));
            }
        }
        user.enabled = flag(body, "accountEnabled", user.enabled)?;
        let profile = &body["passwordProfile"];
        if !profile.is_null() {
            only(profile, &["password", "forceChangePasswordNextSignIn"])?;
            if flag(profile, "forceChangePasswordNextSignIn", false)? {
                return Err(bad(
                    "MCLE has no change-password page: set forceChangePasswordNextSignIn to false.",
                ));
            }
            let value = text(profile, "password")?;
            password(value)?;
            user.password = Some(PasswordHash::new(value).map_err(internal)?);
        }
        user.updated = self.dir.now();
        Ok(())
    }

    pub(crate) fn users_and_groups(&self, op: OpId, call: &Call<'_>) -> Option<Result<OpOutput>> {
        use gen::op::*;
        if op == ME {
            return Some(self.me(call));
        }
        if [
            USERS_CREATE,
            USERS_LIST,
            USERS_GET,
            USERS_UPDATE,
            USERS_DELETE,
        ]
        .contains(&op)
        {
            return Some(self.user_op(op, call));
        }
        let groups = [
            GROUPS_CREATE,
            GROUPS_LIST,
            GROUPS_GET,
            GROUPS_UPDATE,
            GROUPS_DELETE,
            MEMBERS_LIST,
            MEMBERS_ADD,
            MEMBERS_REMOVE,
        ];
        groups.contains(&op).then(|| self.group_op(op, call))
    }

    fn me(&self, call: &Call<'_>) -> Result<OpOutput> {
        let delegated = call.claims["scp"]
            .as_str()
            .is_some_and(|s| s.split(' ').any(|s| s == "User.Read"));
        if !delegated {
            return Err(
                CloudError::access_denied("/me needs a delegated token with User.Read.")
                    .with_code("Authorization_RequestDenied"),
            );
        }
        let user = self
            .all_users(call)
            .into_iter()
            .find(|u| call.claims["oid"] == u.id.as_str() && u.enabled)
            .ok_or_else(|| not_found("me"))?;
        Ok(OpOutput::json(user_view(&user)))
    }

    fn user_op(&self, op: OpId, call: &Call<'_>) -> Result<OpOutput> {
        use gen::op::*;
        let sb = &call.ctx.sandbox;
        let pool = apps::pool(&call.tenant);
        let body = &call.input.body;
        if op == USERS_CREATE {
            for k in ["displayName", "userPrincipalName", "mailNickname"] {
                text(body, k)?;
            }
            if body["passwordProfile"].is_null() || body["accountEnabled"].is_null() {
                return Err(bad("accountEnabled and passwordProfile are required."));
            }
            let now = self.dir.now();
            let id = self.host.ids.uuid().to_string();
            let mut user = User {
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
            };
            self.apply_user(call, &mut user, body)?;
            self.dir.create_user(sb, &pool, &user).map_err(internal)?;
            return Ok(created(user_view(&user)));
        }
        if op == USERS_LIST {
            let items = self.all_users(call).iter().map(user_view).collect();
            let base = &call.ctx.public_base_url;
            return page(call.input, base, "/v1.0/users", items).map(OpOutput::json);
        }
        let mut user = self.user(call, param(call.input, "id")?)?;
        match op {
            USERS_GET => Ok(OpOutput::json(user_view(&user))),
            USERS_UPDATE => {
                self.apply_user(call, &mut user, body)?;
                if !body["passwordProfile"].is_null() {
                    self.dir.revoke_user(sb, &pool, &user.username);
                }
                self.dir.save_user(sb, &pool, &user).map_err(internal)?;
                Ok(OpOutput::empty(204))
            }
            _ => {
                self.dir
                    .delete_user(sb, &pool, &user.username)
                    .map_err(internal)?;
                Ok(OpOutput::empty(204))
            }
        }
    }

    fn group_op(&self, op: OpId, call: &Call<'_>) -> Result<OpOutput> {
        use gen::op::*;
        let sb = &call.ctx.sandbox;
        let pool = apps::pool(&call.tenant);
        let body = &call.input.body;
        let base = &call.ctx.public_base_url;
        let check = |body: &Value| -> Result<()> {
            only(body, GROUP_MEMBERS)?;
            if flag(body, "mailEnabled", false)? || !flag(body, "securityEnabled", true)? {
                return Err(bad("MCLE supports only security groups."));
            }
            Ok(())
        };
        if op == GROUPS_CREATE {
            check(body)?;
            text(body, "displayName")?;
            text(body, "mailNickname")?;
            let now = self.dir.now();
            let group = Group {
                name: self.host.ids.uuid().to_string(),
                description: Some(body.to_string()),
                role_arn: None,
                precedence: None,
                created: now,
                updated: now,
            };
            self.dir.create_group(sb, &pool, &group).map_err(internal)?;
            return Ok(created(group_view(&group)));
        }
        if op == GROUPS_LIST {
            let items = self.dir.groups(sb, &pool).iter().map(group_view).collect();
            return page(call.input, base, "/v1.0/groups", items).map(OpOutput::json);
        }
        let id = param(call.input, "id")?;
        let mut group = self.dir.group(sb, &pool, id).map_err(|_| not_found(id))?;
        match op {
            GROUPS_GET => Ok(OpOutput::json(group_view(&group))),
            GROUPS_UPDATE => {
                check(body)?;
                let mut merged = group_view(&group);
                if let (Some(to), Some(from)) = (merged.as_object_mut(), body.as_object()) {
                    to.remove("id");
                    to.extend(from.clone());
                }
                text(&merged, "displayName")?;
                group.description = Some(merged.to_string());
                group.updated = self.dir.now();
                self.dir.save_group(sb, &pool, &group).map_err(internal)?;
                Ok(OpOutput::empty(204))
            }
            GROUPS_DELETE => {
                self.dir.delete_group(sb, &pool, id).map_err(internal)?;
                Ok(OpOutput::empty(204))
            }
            MEMBERS_LIST => {
                let items = self
                    .all_users(call)
                    .iter()
                    .filter(|u| u.groups.contains(id))
                    .map(|u| {
                        let mut v = user_view(u);
                        v["@odata.type"] = json!("#microsoft.graph.user");
                        v
                    })
                    .collect();
                let path = format!("/v1.0/groups/{id}/members");
                page(call.input, base, &path, items).map(OpOutput::json)
            }
            MEMBERS_ADD => {
                let reference = body["@odata.id"]
                    .as_str()
                    .ok_or_else(|| bad("@odata.id is required."))?;
                only(body, &[])?;
                let member = reference.rsplit('/').next().unwrap_or_default();
                let mut user = self.user(call, member)?;
                if !user.groups.insert(id.to_string()) {
                    return Err(bad("One or more added object references already exist."));
                }
                self.dir.save_user(sb, &pool, &user).map_err(internal)?;
                Ok(OpOutput::empty(204))
            }
            _ => {
                let member = param(call.input, "memberId")?;
                let mut user = self.user(call, member)?;
                if !user.groups.remove(id) {
                    return Err(not_found(member));
                }
                self.dir.save_user(sb, &pool, &user).map_err(internal)?;
                Ok(OpOutput::empty(204))
            }
        }
    }
}
