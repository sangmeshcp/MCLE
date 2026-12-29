#![forbid(unsafe_code)]
//! The identity store of IAM Identity Center: users, groups and memberships. The store's id is
//! derived from the account, as is the instance that `ssoadmin` reports it under.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

const USERS: &str = "identitystore-users";
const GROUPS: &str = "identitystore-groups";
const MEMBERSHIPS: &str = "identitystore-memberships";
const PAGE: usize = 100;

/// The members of a user that a caller sets.
const USER_MEMBERS: [&str; 17] = [
    "UserName",
    "Name",
    "DisplayName",
    "NickName",
    "ProfileUrl",
    "Emails",
    "Addresses",
    "PhoneNumbers",
    "UserType",
    "Title",
    "PreferredLanguage",
    "Locale",
    "Timezone",
    "Photos",
    "Website",
    "Birthdate",
    "Roles",
];

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

fn missing(what: &str, id: &str) -> CloudError {
    CloudError::not_found(format!("{what} {id} not found.")).with_code("ResourceNotFoundException")
}

fn duplicate(what: &str) -> CloudError {
    CloudError::conflict(format!("Duplicate {what}."))
        .with_code("ConflictException")
        .with_status(409)
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn account(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Aws { account, .. } => account.clone(),
        _ => "000000000000".into(),
    }
}

/// The identity store of an account: `d-` and ten hex digits.
fn store_id(account: &str) -> String {
    let digest = Sha256::digest(account.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("d-{}", hex.get(..10).unwrap_or_default())
}

struct Directory {
    host: Host,
    users: Store<Value>,
    groups: Store<Value>,
    memberships: Store<Value>,
    /// Serializes uniqueness checks and read-modify-write.
    changes: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Directory {
        host: host.clone(),
        users: Store::new(host.state.clone(), USERS),
        groups: Store::new(host.state.clone(), GROUPS),
        memberships: Store::new(host.state.clone(), MEMBERSHIPS),
        changes: Mutex::new(()),
    })
}

fn pascal(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
        .unwrap_or_default()
}

/// Update operations carry camelCase member names at every depth.
fn pascal_keys(v: &Value) -> Value {
    match v {
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, v)| (pascal(k), pascal_keys(v))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(pascal_keys).collect()),
        other => other.clone(),
    }
}

fn check_user(user: &Value) -> Result<(), CloudError> {
    let name = text(user, "UserName");
    if name.is_empty() || name.len() > 128 || name.chars().any(char::is_whitespace) {
        return Err(invalid(
            "UserName must be 1 to 128 characters without spaces.",
        ));
    }
    if ["Administrator", "AWSAdministrators"]
        .iter()
        .any(|r| r.eq_ignore_ascii_case(name))
    {
        return Err(invalid(format!("UserName {name} is reserved.")));
    }
    let primaries = |k: &str| {
        user[k]
            .as_array()
            .map_or(0, |l| l.iter().filter(|e| e["Primary"] == true).count())
    };
    for k in ["Emails", "Addresses", "PhoneNumbers", "Photos", "Roles"] {
        if primaries(k) > 1 {
            return Err(invalid(format!("Only one of {k} can be primary.")));
        }
    }
    Ok(())
}

/// The value of a unique attribute, lowercased.
fn attribute(record: &Value, path: &str) -> Vec<String> {
    match path.to_ascii_lowercase().as_str() {
        "username" => vec![text(record, "UserName").to_lowercase()],
        "displayname" => vec![text(record, "DisplayName").to_lowercase()],
        "emails.value" => record["Emails"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| text(e, "Value").to_lowercase())
            .collect(),
        _ => Vec::new(),
    }
}

impl Directory {
    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp_nanos() as f64 / 1e9
    }

    fn new_id(&self, ctx: &RequestContext) -> String {
        let store = store_id(&account(ctx));
        format!(
            "{}-{}",
            store.trim_start_matches("d-"),
            self.host.ids.uuid()
        )
    }

    fn arn(ctx: &RequestContext, kind: &str, id: &str) -> String {
        format!(
            "arn:aws:identitystore:::{kind}/{}",
            if id.is_empty() {
                account(ctx)
            } else {
                id.into()
            }
        )
    }

    fn all(&self, ctx: &RequestContext, store: &Store<Value>) -> Vec<Value> {
        store
            .list(&ctx.sandbox, &format!("{}/", account(ctx)))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    fn get(
        &self,
        ctx: &RequestContext,
        store: &Store<Value>,
        what: &str,
        id: &str,
    ) -> Result<Value, CloudError> {
        store
            .get(&ctx.sandbox, &format!("{}/{id}", account(ctx)))
            .ok_or_else(|| missing(what, id))
    }

    fn put(
        &self,
        ctx: &RequestContext,
        store: &Store<Value>,
        id: &str,
        v: &Value,
    ) -> Result<(), CloudError> {
        store.put(&ctx.sandbox, &format!("{}/{id}", account(ctx)), v)?;
        Ok(())
    }

    fn delete(&self, ctx: &RequestContext, store: &Store<Value>, id: &str) {
        store.delete(&ctx.sandbox, &format!("{}/{id}", account(ctx)));
    }

    fn stamp(&self, ctx: &RequestContext, record: &mut Value, created: bool) {
        let by = ctx.principal.id.clone();
        let now = self.now();
        if created {
            record["CreatedAt"] = json!(now);
            record["CreatedBy"] = json!(by);
        }
        record["UpdatedAt"] = json!(now);
        record["UpdatedBy"] = json!(by);
    }

    fn unique(
        all: &[Value],
        record: &Value,
        id_member: &str,
        paths: &[&str],
    ) -> Result<(), CloudError> {
        for path in paths {
            let mine = attribute(record, path);
            let clash = all
                .iter()
                .filter(|o| o[id_member] != record[id_member])
                .any(|o| {
                    attribute(o, path)
                        .iter()
                        .any(|v| !v.is_empty() && mine.contains(v))
                });
            if clash {
                return Err(duplicate(path));
            }
        }
        Ok(())
    }

    fn page(body: &Value, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
        let start = match body["NextToken"].as_str() {
            None | Some("") => 0,
            Some(t) => t
                .parse::<usize>()
                .map_err(|_| invalid("NextToken is not valid."))?,
        };
        let size = body["MaxResults"]
            .as_u64()
            .map_or(PAGE, |n| (n as usize).clamp(1, PAGE));
        let end = items.len().min(start.saturating_add(size));
        let mut out = json!({ member: items.get(start..end).unwrap_or_default() });
        if end < items.len() {
            out["NextToken"] = json!(end.to_string());
        }
        Ok(out)
    }

    fn create_user(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        if !body["Extensions"].is_null() {
            return Err(invalid("MCLE does not support user extensions."));
        }
        let id = self.new_id(ctx);
        let mut user = Map::new();
        for k in USER_MEMBERS {
            if let Some(v) = body.get(k).filter(|v| !v.is_null()) {
                user.insert(k.into(), v.clone());
            }
        }
        let mut user = Value::Object(user);
        check_user(&user)?;
        user["UserId"] = json!(id);
        user["UserArn"] = json!(Self::arn(ctx, "user", &id));
        user["IdentityStoreId"] = body["IdentityStoreId"].clone();
        user["Revision"] = json!("1");
        user["UserStatus"] = json!("ENABLED");
        self.stamp(ctx, &mut user, true);
        Self::unique(
            &self.all(ctx, &self.users),
            &user,
            "UserId",
            &["userName", "emails.value"],
        )?;
        self.put(ctx, &self.users, &id, &user)?;
        Ok(
            json!({"IdentityStoreId": user["IdentityStoreId"], "UserId": id,
                  "UserArn": user["UserArn"], "Revision": "1"}),
        )
    }

    fn operations(record: &mut Value, body: &Value, allowed: &[&str]) -> Result<(), CloudError> {
        let ops = body["Operations"]
            .as_array()
            .filter(|o| !o.is_empty() && o.len() <= 100)
            .ok_or_else(|| invalid("Operations must hold 1 to 100 changes."))?;
        for op in ops {
            let path: Vec<String> = text(op, "AttributePath").split('.').map(pascal).collect();
            let top = path.first().map(String::as_str).unwrap_or_default();
            if !allowed.contains(&top) || path.len() > 2 || (path.len() == 2 && top != "Name") {
                return Err(invalid(format!(
                    "AttributePath {} cannot be changed.",
                    text(op, "AttributePath")
                )));
            }
            let value = pascal_keys(&op["AttributeValue"]);
            let target = match path.get(1) {
                Some(inner) => {
                    if !record[top].is_object() {
                        record[top] = json!({});
                    }
                    record[top].as_object_mut().map(|o| (o, inner.clone()))
                }
                None => record.as_object_mut().map(|o| (o, top.to_string())),
            };
            if let Some((o, key)) = target {
                if value.is_null() {
                    o.remove(&key);
                } else {
                    o.insert(key, value);
                }
            }
        }
        Ok(())
    }

    fn update(&self, ctx: &RequestContext, body: &Value, user: bool) -> Result<Value, CloudError> {
        let (store, what, id_member, arn_member) = if user {
            (&self.users, "USER", "UserId", "UserArn")
        } else {
            (&self.groups, "GROUP", "GroupId", "GroupArn")
        };
        let id = text(body, id_member).to_string();
        let mut record = self.get(ctx, store, what, &id)?;
        if body["Revision"]
            .as_str()
            .is_some_and(|r| record["Revision"] != r)
        {
            return Err(duplicate("revision: the resource changed"));
        }
        if user {
            Self::operations(&mut record, body, &USER_MEMBERS)?;
            check_user(&record)?;
            Self::unique(
                &self.all(ctx, store),
                &record,
                id_member,
                &["userName", "emails.value"],
            )?;
        } else {
            Self::operations(&mut record, body, &["DisplayName", "Description"])?;
            Self::unique(&self.all(ctx, store), &record, id_member, &["displayName"])?;
        }
        let revision = text(&record, "Revision").parse::<u64>().unwrap_or(0) + 1;
        record["Revision"] = json!(revision.to_string());
        self.stamp(ctx, &mut record, false);
        self.put(ctx, store, &id, &record)?;
        Ok(
            json!({"IdentityStoreId": record["IdentityStoreId"], id_member: id,
                  arn_member: record[arn_member], "Revision": record["Revision"]}),
        )
    }

    fn create_group(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = text(body, "DisplayName");
        if name.is_empty() || name.len() > 1024 {
            return Err(invalid("DisplayName must be 1 to 1024 characters."));
        }
        let id = self.new_id(ctx);
        let mut group = json!({
            "GroupId": id, "GroupArn": Self::arn(ctx, "group", &id), "DisplayName": name,
            "IdentityStoreId": body["IdentityStoreId"], "Revision": "1",
        });
        if let Some(d) = body["Description"].as_str() {
            group["Description"] = json!(d);
        }
        self.stamp(ctx, &mut group, true);
        Self::unique(
            &self.all(ctx, &self.groups),
            &group,
            "GroupId",
            &["displayName"],
        )?;
        self.put(ctx, &self.groups, &id, &group)?;
        Ok(
            json!({"IdentityStoreId": group["IdentityStoreId"], "GroupId": id,
                  "GroupArn": group["GroupArn"], "Revision": "1"}),
        )
    }

    /// The record whose unique attribute `AlternateIdentifier` names.
    fn find(&self, ctx: &RequestContext, body: &Value, user: bool) -> Result<Value, CloudError> {
        let what = if user { "USER" } else { "GROUP" };
        let unique = &body["AlternateIdentifier"]["UniqueAttribute"];
        let path = text(unique, "AttributePath");
        let lower = path.to_ascii_lowercase();
        let supported = if user {
            matches!(lower.as_str(), "username" | "emails.value")
        } else {
            lower == "displayname"
        };
        let value = unique["AttributeValue"].as_str().unwrap_or_default();
        if !supported || value.is_empty() {
            return Err(invalid(
                "MCLE resolves userName, emails.value and displayName, not external ids.",
            ));
        }
        self.all(ctx, if user { &self.users } else { &self.groups })
            .into_iter()
            .find(|r| attribute(r, path).contains(&value.to_lowercase()))
            .ok_or_else(|| missing(what, value))
    }

    fn list(&self, ctx: &RequestContext, body: &Value, user: bool) -> Result<Value, CloudError> {
        let store = if user { &self.users } else { &self.groups };
        let mut items = self.all(ctx, store);
        for f in body["Filters"].as_array().into_iter().flatten() {
            let path = text(f, "AttributePath");
            let want = text(f, "AttributeValue").to_lowercase();
            let supported = if user { "UserName" } else { "DisplayName" };
            if !path.eq_ignore_ascii_case(supported) {
                return Err(invalid(format!("Only {supported} can be filtered on.")));
            }
            items.retain(|r| attribute(r, path).contains(&want));
        }
        items.sort_by_key(|r| {
            (
                r["CreatedAt"].as_f64().map(|t| t as i64),
                text(r, if user { "UserId" } else { "GroupId" }).to_string(),
            )
        });
        Self::page(body, if user { "Users" } else { "Groups" }, items)
    }

    fn member(body: &Value) -> Result<&str, CloudError> {
        body["MemberId"]["UserId"]
            .as_str()
            .ok_or_else(|| invalid("MemberId.UserId is required."))
    }

    fn membership_of(&self, ctx: &RequestContext, group: &str, user: &str) -> Option<Value> {
        self.all(ctx, &self.memberships)
            .into_iter()
            .find(|m| m["GroupId"] == group && m["MemberId"]["UserId"] == user)
    }

    fn create_membership(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let group = text(body, "GroupId");
        let user = Self::member(body)?;
        self.get(ctx, &self.groups, "GROUP", group)?;
        self.get(ctx, &self.users, "USER", user)?;
        if self.membership_of(ctx, group, user).is_some() {
            return Err(duplicate("group membership"));
        }
        let id = self.new_id(ctx);
        let mut m = json!({
            "MembershipId": id, "MembershipArn": Self::arn(ctx, "membership", &id),
            "IdentityStoreId": body["IdentityStoreId"], "GroupId": group,
            "MemberId": {"UserId": user},
        });
        self.stamp(ctx, &mut m, true);
        self.put(ctx, &self.memberships, &id, &m)?;
        Ok(
            json!({"IdentityStoreId": m["IdentityStoreId"], "MembershipId": id,
                  "MembershipArn": m["MembershipArn"]}),
        )
    }

    fn serve(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let store = store_id(&account(ctx));
        if op != "ListIdentityStores" && text(body, "IdentityStoreId") != store {
            return Err(missing("IDENTITY_STORE", text(body, "IdentityStoreId")));
        }
        let _guard = self.changes.lock().unwrap_or_else(|e| e.into_inner());
        match op {
            "CreateUser" => self.create_user(ctx, body),
            "DescribeUser" => self.get(ctx, &self.users, "USER", text(body, "UserId")),
            "UpdateUser" => self.update(ctx, body, true),
            "DeleteUser" => {
                let id = text(body, "UserId");
                self.get(ctx, &self.users, "USER", id)?;
                for m in self.all(ctx, &self.memberships) {
                    if m["MemberId"]["UserId"] == id {
                        self.delete(ctx, &self.memberships, text(&m, "MembershipId"));
                    }
                }
                self.delete(ctx, &self.users, id);
                Ok(json!({}))
            }
            "ListUsers" => self.list(ctx, body, true),
            "GetUserId" => {
                let u = self.find(ctx, body, true)?;
                Ok(
                    json!({"IdentityStoreId": store, "UserId": u["UserId"], "UserArn": u["UserArn"]}),
                )
            }
            "CreateGroup" => self.create_group(ctx, body),
            "DescribeGroup" => self.get(ctx, &self.groups, "GROUP", text(body, "GroupId")),
            "UpdateGroup" => self.update(ctx, body, false),
            "DeleteGroup" => {
                let id = text(body, "GroupId");
                self.get(ctx, &self.groups, "GROUP", id)?;
                for m in self.all(ctx, &self.memberships) {
                    if m["GroupId"] == id {
                        self.delete(ctx, &self.memberships, text(&m, "MembershipId"));
                    }
                }
                self.delete(ctx, &self.groups, id);
                Ok(json!({}))
            }
            "ListGroups" => self.list(ctx, body, false),
            "GetGroupId" => {
                let g = self.find(ctx, body, false)?;
                Ok(
                    json!({"IdentityStoreId": store, "GroupId": g["GroupId"], "GroupArn": g["GroupArn"]}),
                )
            }
            "CreateGroupMembership" => self.create_membership(ctx, body),
            "DescribeGroupMembership" => self.get(
                ctx,
                &self.memberships,
                "GROUP_MEMBERSHIP",
                text(body, "MembershipId"),
            ),
            "DeleteGroupMembership" => {
                let id = text(body, "MembershipId");
                self.get(ctx, &self.memberships, "GROUP_MEMBERSHIP", id)?;
                self.delete(ctx, &self.memberships, id);
                Ok(json!({}))
            }
            "GetGroupMembershipId" => {
                let group = text(body, "GroupId");
                let user = Self::member(body)?;
                let m = self
                    .membership_of(ctx, group, user)
                    .ok_or_else(|| missing("GROUP_MEMBERSHIP", user))?;
                Ok(
                    json!({"IdentityStoreId": store, "MembershipId": m["MembershipId"],
                          "MembershipArn": m["MembershipArn"]}),
                )
            }
            "ListGroupMemberships" => {
                let group = text(body, "GroupId");
                self.get(ctx, &self.groups, "GROUP", group)?;
                let mut all = self.all(ctx, &self.memberships);
                all.retain(|m| m["GroupId"] == group);
                Self::page(body, "GroupMemberships", all)
            }
            "ListGroupMembershipsForMember" => {
                let user = Self::member(body)?;
                self.get(ctx, &self.users, "USER", user)?;
                let mut all = self.all(ctx, &self.memberships);
                all.retain(|m| m["MemberId"]["UserId"] == user);
                Self::page(body, "GroupMemberships", all)
            }
            "IsMemberInGroups" => {
                let user = Self::member(body)?;
                let groups = body["GroupIds"]
                    .as_array()
                    .ok_or_else(|| invalid("GroupIds is required."))?;
                let results: Vec<Value> = groups
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|g| {
                        json!({"GroupId": g, "MemberId": {"UserId": user},
                               "MembershipExists": self.membership_of(ctx, g, user).is_some()})
                    })
                    .collect();
                Ok(json!({ "Results": results }))
            }
            "ListIdentityStores" => Self::page(
                body,
                "IdentityStores",
                vec![json!({"IdentityStoreId": store,
                            "IdentityStoreArn": format!("arn:aws:identitystore::{}:identitystore/{store}", account(ctx))})],
            ),
            "DescribeIdentityStore" => Ok(json!({"IdentityStoreId": store,
                "IdentityStoreArn": format!("arn:aws:identitystore::{}:identitystore/{store}", account(ctx))})),
            name => Err(CloudError::not_implemented("identitystore", name)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Directory {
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
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        Ok(OpOutput::json(self.serve(ctx, meta.name, &input.body)?))
    }
}
