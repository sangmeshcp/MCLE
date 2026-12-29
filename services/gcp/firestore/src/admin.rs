//! Databases, composite indexes and field overrides. They are recorded for tools that manage
//! them; queries do not depend on them.

use crate::{err, Firestore};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, CrudTarget, OpInput, RequestContext};
use serde_json::{json, Value};

const DATABASE: &str = "firestore_database";
const INDEX: &str = "firestore_index";
const FIELD: &str = "firestore_field";
const SCHEDULE: &str = "firestore_backup_schedule";

fn invalid(message: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "INVALID_ARGUMENT", message)
}

fn missing(name: &str) -> CloudError {
    err(
        ErrorKind::NotFound,
        "NOT_FOUND",
        format!("'{name}' does not exist."),
    )
}

/// A schedule runs daily or weekly and keeps its backups for a while.
fn check_schedule(body: &Value) -> Result<(), CloudError> {
    if body["dailyRecurrence"].is_object() == body["weeklyRecurrence"].is_object() {
        return Err(invalid(
            "Exactly one of dailyRecurrence and weeklyRecurrence is required.",
        ));
    }
    let seconds = body["retention"]
        .as_str()
        .and_then(|r| r.strip_suffix('s'))
        .and_then(|r| r.parse::<u64>().ok());
    // At most 14 weeks.
    match seconds {
        Some(s) if s > 0 && s <= 14 * 7 * 86_400 => Ok(()),
        _ => Err(invalid("retention must be a duration of at most 14 weeks.")),
    }
}

fn target(parent: &str, id: &str) -> CrudTarget {
    CrudTarget {
        id: format!("{parent}/{id}"),
        name: id.to_string(),
        parent: format!("{parent}/"),
    }
}

impl Firestore {
    fn done(&self, database: &str, kind: &str, mut response: Value) -> Value {
        response["@type"] = json!(format!(
            "type.googleapis.com/google.firestore.admin.v1.{kind}"
        ));
        json!({
            "name": format!("{database}/operations/{}", self.host.ids.hex(16)),
            "done": true,
            "response": response,
        })
    }

    pub(crate) fn admin(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let p = |k| input.param(k).unwrap_or_default();
        let databases = format!("projects/{}/databases", p("projectsId"));
        let database = format!("{databases}/{}", p("databasesId"));
        let group = format!("{database}/collectionGroups/{}", p("collectionGroupsId"));
        let schedule = format!("{database}/backupSchedules/{}", p("backupSchedulesId"));
        let get = |ty: &str, id: &str| self.crud.get(sb, ty, id).ok_or_else(|| missing(id));
        let body = input.body.clone();
        let now = crate::timestamp(self.host.clock.now());
        let mut parts = op.rsplit('.');
        let method = parts.next().unwrap_or_default();
        let kind = parts.next().unwrap_or_default();
        Ok(match (kind, method) {
            ("databases", "create") => {
                let id = input.query("databaseId").unwrap_or_default();
                let valid = id == "(default)"
                    || (id.len() >= 4
                        && id.len() <= 63
                        && id.starts_with(|c: char| c.is_ascii_lowercase())
                        && id
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
                if !valid {
                    return Err(invalid(format!("Invalid database id '{id}'.")));
                }
                for field in ["type", "locationId"] {
                    // Clients that ask for `enum-encoding=int` send enums as numbers.
                    if body[field].as_str().is_none_or(str::is_empty) && !body[field].is_u64() {
                        return Err(invalid(format!("database.{field} is required.")));
                    }
                }
                let t = target(&databases, id);
                let mut body = body;
                body["name"] = json!(t.id);
                body["uid"] = json!(self.host.ids.uuid().to_string());
                body["createTime"] = json!(now);
                body["updateTime"] = json!(now);
                body["etag"] = json!(self.host.ids.hex(8));
                for (k, v) in [
                    ("concurrencyMode", "PESSIMISTIC"),
                    ("deleteProtectionState", "DELETE_PROTECTION_DISABLED"),
                    (
                        "pointInTimeRecoveryEnablement",
                        "POINT_IN_TIME_RECOVERY_DISABLED",
                    ),
                ] {
                    if body[k].is_null() {
                        body[k] = json!(v);
                    }
                }
                let rec = self.crud.create(sb, DATABASE, &t, body)?.ok_or_else(|| {
                    err(
                        ErrorKind::AlreadyExists,
                        "ALREADY_EXISTS",
                        "Database already exists.",
                    )
                })?;
                self.done(&rec.id, "Database", rec.body.clone())
            }
            ("backupSchedules", "create") => {
                get(DATABASE, &database)?;
                check_schedule(&body)?;
                let weekly = body["weeklyRecurrence"].is_object();
                let exists = self
                    .crud
                    .list(sb, SCHEDULE, &format!("{database}/backupSchedules/"))
                    .iter()
                    .any(|r| r.body["weeklyRecurrence"].is_object() == weekly);
                if exists {
                    return Err(err(
                        ErrorKind::AlreadyExists,
                        "ALREADY_EXISTS",
                        "The database already has a backup schedule with this recurrence.",
                    ));
                }
                let t = target(
                    &format!("{database}/backupSchedules"),
                    &self.host.ids.hex(10),
                );
                let mut body = body;
                body["name"] = json!(t.id);
                body["createTime"] = json!(now);
                body["updateTime"] = json!(now);
                self.crud.create(sb, SCHEDULE, &t, body.clone())?;
                body
            }
            ("backupSchedules", "get") => get(SCHEDULE, &schedule)?.body,
            ("backupSchedules", "list") => {
                let all: Vec<Value> = self
                    .crud
                    .list(sb, SCHEDULE, &format!("{database}/backupSchedules/"))
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                json!({"backupSchedules": all})
            }
            ("backupSchedules", "patch") => {
                let rec = get(SCHEDULE, &schedule)?;
                let mut merged = rec.body.clone();
                if !body["retention"].is_null() {
                    merged["retention"] = body["retention"].clone();
                }
                check_schedule(&merged)?;
                merged["updateTime"] = json!(now);
                self.crud.replace(sb, rec, merged)?.body
            }
            ("backupSchedules", "delete") => {
                get(SCHEDULE, &schedule)?;
                self.crud.delete(sb, SCHEDULE, &schedule);
                json!({})
            }
            ("databases", "get") => get(DATABASE, &database)?.body,
            ("databases", "list") => {
                let all: Vec<Value> = self
                    .crud
                    .list(sb, DATABASE, &format!("{databases}/"))
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                json!({"databases": all})
            }
            ("databases", "patch") => {
                let rec = get(DATABASE, &database)?;
                let mut merged = rec.body.clone();
                let mask = input.query("updateMask").unwrap_or_default();
                for (k, v) in body.as_object().into_iter().flatten() {
                    let named = mask.is_empty() || mask.split(',').any(|m| m == k);
                    if named && !matches!(k.as_str(), "name" | "uid" | "createTime") {
                        merged[k] = v.clone();
                    }
                }
                merged["updateTime"] = json!(now);
                merged["etag"] = json!(self.host.ids.hex(8));
                let rec = self.crud.replace(sb, rec, merged)?;
                self.done(&database, "Database", rec.body)
            }
            ("databases", "delete") => {
                let rec = get(DATABASE, &database)?;
                if rec.body["deleteProtectionState"] == "DELETE_PROTECTION_ENABLED" {
                    return Err(err(
                        ErrorKind::InvalidArgument,
                        "FAILED_PRECONDITION",
                        "The database has delete protection enabled.",
                    ));
                }
                self.crud.delete(sb, DATABASE, &database);
                self.done(&database, "Database", rec.body)
            }
            ("indexes", "create") => {
                let fields = body["fields"].as_array().map_or(0, Vec::len);
                if fields < 2 && body["fields"][0]["vectorConfig"].is_null() {
                    return Err(invalid(
                        "this index is not necessary, configure using single field index controls",
                    ));
                }
                let t = target(&format!("{group}/indexes"), &self.host.ids.hex(10));
                let mut body = body;
                body["name"] = json!(t.id);
                body["state"] = json!("READY");
                if body["queryScope"].is_null() {
                    body["queryScope"] = json!("COLLECTION");
                }
                let same = self.crud.list(sb, INDEX, &t.parent).iter().any(|r| {
                    r.body["fields"] == body["fields"] && r.body["queryScope"] == body["queryScope"]
                });
                if same {
                    return Err(err(
                        ErrorKind::AlreadyExists,
                        "ALREADY_EXISTS",
                        "index already exists",
                    ));
                }
                self.crud.create(sb, INDEX, &t, body.clone())?;
                self.done(&database, "Index", body)
            }
            ("indexes", "get") => get(INDEX, &format!("{group}/indexes/{}", p("indexesId")))?.body,
            ("indexes", "list") => {
                let all: Vec<Value> = self
                    .crud
                    .list(sb, INDEX, &format!("{group}/indexes/"))
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                json!({"indexes": all})
            }
            ("indexes", "delete") => {
                let name = format!("{group}/indexes/{}", p("indexesId"));
                self.crud
                    .delete(sb, INDEX, &name)
                    .ok_or_else(|| missing(&name))?;
                json!({})
            }
            ("fields", "get") => {
                let name = format!("{group}/fields/{}", p("fieldsId"));
                self.crud.get(sb, FIELD, &name).map_or_else(
                    || json!({"name": name, "indexConfig": {"usesAncestorConfig": true}}),
                    |r| r.body,
                )
            }
            ("fields", "list") => {
                let all: Vec<Value> = self
                    .crud
                    .list(sb, FIELD, &format!("{group}/fields/"))
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                json!({"fields": all})
            }
            ("fields", "patch") => {
                let t = target(&format!("{group}/fields"), p("fieldsId"));
                let mut body = body;
                body["name"] = json!(t.id);
                if let Some(rec) = self.crud.get(sb, FIELD, &t.id) {
                    // Only the settings named by the request change.
                    for k in ["indexConfig", "ttlConfig"] {
                        let mask = input.query("updateMask").unwrap_or_default();
                        if !mask.is_empty() && !mask.split(',').any(|m| m == k) {
                            body[k] = rec.body[k].clone();
                        }
                    }
                    self.crud.delete(sb, FIELD, &t.id);
                }
                if body["ttlConfig"].is_object() {
                    body["ttlConfig"] = json!({"state": "ACTIVE"});
                }
                if let Some(o) = body.as_object_mut() {
                    o.retain(|_, v| !v.is_null());
                }
                self.crud.create(sb, FIELD, &t, body.clone())?;
                self.done(&database, "Index", body)
            }
            _ => return Err(CloudError::not_implemented("firestore", op)),
        })
    }
}
