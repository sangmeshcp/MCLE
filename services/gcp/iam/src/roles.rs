//! Custom roles. A deleted role can be restored for 7 days; its id stays taken for 37.

use crate::{error, failed_precondition, not_found, Iam};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use mcle_cloud_gcp::{iam, query, ts};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

const UNDELETE_WINDOW: Duration = Duration::days(7);
const ID_HELD: Duration = Duration::days(37);
const STAGES: &[&str] = &["ALPHA", "BETA", "GA", "DEPRECATED", "DISABLED", "EAP"];
const FIELDS: &[&str] = &["title", "description", "includedPermissions", "stage"];

fn invalid(message: impl Into<String>) -> CloudError {
    error(ErrorKind::InvalidArgument, "INVALID_ARGUMENT", message)
}

fn stale() -> CloudError {
    error(ErrorKind::Conflict, "ABORTED", "There were concurrent policy changes. Please retry the whole read-modify-write with exponential backoff.")
}

fn check_fields(role: &Value) -> Result<(), CloudError> {
    if let Some(stage) = role.get("stage") {
        if !stage.as_str().is_some_and(|s| STAGES.contains(&s)) {
            return Err(invalid(format!("Unknown role launch stage {stage}.")));
        }
    }
    if let Some(permissions) = role.get("includedPermissions") {
        let fine = permissions.as_array().is_some_and(|all| {
            all.iter().all(|p| {
                p.as_str().is_some_and(|p| {
                    p.split('.').count() >= 3
                        && p.split('.').all(|s| !s.is_empty())
                        && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '.')
                })
            })
        });
        if !fine {
            return Err(invalid(
                "includedPermissions must be permission names of the form service.resource.verb.",
            ));
        }
    }
    Ok(())
}

fn view(mut role: Value) -> Value {
    if let Some(o) = role.as_object_mut() {
        o.remove("_deletedAt");
    }
    role
}

impl Iam {
    fn age(&self, role: &Value) -> Option<Duration> {
        let at = OffsetDateTime::parse(role["_deletedAt"].as_str()?, &Rfc3339).ok()?;
        Some(self.host.clock.now() - at)
    }

    fn role(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        iam::custom_roles(&self.host)
            .get(&ctx.sandbox, name)
            .filter(|r| self.age(r).is_none_or(|a| a < ID_HELD))
            .ok_or_else(|| not_found(format!("The role named {name} was not found.")))
    }

    fn store_role(&self, ctx: &RequestContext, role: &mut Value) -> Result<(), CloudError> {
        role["etag"] = json!(STANDARD.encode(self.host.ids.alnum(12)));
        iam::put_role(&self.host, &ctx.sandbox, role)
    }

    pub(crate) fn role_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (kind, verb) = op.split_once(".roles.").unwrap_or_default();
        let owner = input.param(&format!("{kind}Id")).unwrap_or_default();
        let parent = format!("{kind}/{owner}");
        if verb == "create" {
            return self.create_role(ctx, &parent, input);
        }
        if verb == "list" {
            let deleted = query(input, "showDeleted") == Some("true");
            let full = input.query("view") == Some("FULL");
            let roles: Vec<Value> = iam::custom_roles(&self.host)
                .list(&ctx.sandbox, &format!("{parent}/roles/"))
                .into_iter()
                .map(|(_, r)| r)
                .filter(|r| self.age(r).is_none_or(|a| a < ID_HELD))
                .filter(|r| deleted || r["deleted"] != true)
                .map(|mut r| {
                    if let Some(o) = r.as_object_mut().filter(|_| !full) {
                        o.remove("includedPermissions");
                    }
                    view(r)
                })
                .collect();
            return crate::page(input, "roles", roles, 300);
        }
        let name = format!(
            "{parent}/roles/{}",
            input.param("rolesId").unwrap_or_default()
        );
        let mut role = self.role(ctx, &name)?;
        match verb {
            "get" => {}
            "patch" => {
                if role["deleted"] == true {
                    return Err(failed_precondition(format!("The role {name} is deleted.")));
                }
                if input
                    .body_str("etag")
                    .is_some_and(|sent| role["etag"].as_str() != Some(sent))
                {
                    return Err(stale());
                }
                check_fields(&input.body)?;
                let mask: Vec<String> = match query(input, "updateMask") {
                    Some(m) => m
                        .split(',')
                        .map(|f| {
                            f.trim()
                                .replace("included_permissions", "includedPermissions")
                        })
                        .collect(),
                    None => FIELDS
                        .iter()
                        .filter(|f| input.body.get(**f).is_some())
                        .map(|f| f.to_string())
                        .collect(),
                };
                for field in mask {
                    if !FIELDS.contains(&field.as_str()) {
                        return Err(invalid(format!(
                            "Field {field} of a role cannot be updated."
                        )));
                    }
                    match input.body.get(&field) {
                        Some(v) => role[&field] = v.clone(),
                        None => {
                            if let Some(o) = role.as_object_mut() {
                                o.remove(&field);
                            }
                        }
                    }
                }
                self.store_role(ctx, &mut role)?;
            }
            "delete" => {
                if role["deleted"] == true {
                    return Err(failed_precondition(format!(
                        "You cannot delete the role {name}: it is already deleted."
                    )));
                }
                if input
                    .query("etag")
                    .is_some_and(|sent| role["etag"].as_str() != Some(sent))
                {
                    return Err(stale());
                }
                role["deleted"] = json!(true);
                role["_deletedAt"] = json!(ts(self.host.clock.now()));
                self.store_role(ctx, &mut role)?;
            }
            "undelete" => {
                if role["deleted"] != true {
                    return Err(failed_precondition(format!(
                        "The role {name} is not deleted."
                    )));
                }
                if self.age(&role).is_some_and(|a| a > UNDELETE_WINDOW) {
                    return Err(failed_precondition(format!(
                        "The role {name} was deleted more than 7 days ago."
                    )));
                }
                if input
                    .body_str("etag")
                    .is_some_and(|sent| role["etag"].as_str() != Some(sent))
                {
                    return Err(stale());
                }
                if let Some(o) = role.as_object_mut() {
                    o.remove("deleted");
                    o.remove("_deletedAt");
                }
                self.store_role(ctx, &mut role)?;
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
        Ok(view(role))
    }

    fn create_role(
        &self,
        ctx: &RequestContext,
        parent: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let id = input.body_str("roleId").unwrap_or_default();
        let valid = (3..=64).contains(&id.len())
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        if !valid {
            return Err(invalid(format!(
                "Role id {id:?} must be 3-64 characters of letters, digits, '_' or '.'."
            )));
        }
        let name = format!("{parent}/roles/{id}");
        if self.role(ctx, &name).is_ok() {
            return Err(error(
                ErrorKind::AlreadyExists,
                "ALREADY_EXISTS",
                format!("A role named {name} already exists, or was deleted recently."),
            ));
        }
        let mut role = input.body.get("role").cloned().unwrap_or_else(|| json!({}));
        check_fields(&role)?;
        let Some(o) = role.as_object_mut() else {
            return Err(invalid("role must be an object."));
        };
        o.retain(|k, _| FIELDS.contains(&k.as_str()));
        o.entry("includedPermissions").or_insert(json!([]));
        o.entry("stage").or_insert(json!("GA"));
        o.insert("name".into(), json!(name));
        self.store_role(ctx, &mut role)?;
        Ok(role)
    }
}
