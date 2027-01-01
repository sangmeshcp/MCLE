//! Maintenance windows, their targets and tasks. They are kept and checked; no window opens.

use crate::store::{error, filters, invalid, list, page, pick, required, text};
use crate::Ssm;
use mcle_sdk::{CloudError, CrudRecord, OpInput, RequestContext};
use serde_json::{json, Value};

const WINDOW: &str = "maintenance_window";
const TARGET: &str = "window_target";
const TASK: &str = "window_task";

const WINDOW_FIELDS: [&str; 11] = [
    "Name",
    "Description",
    "StartDate",
    "EndDate",
    "Schedule",
    "ScheduleTimezone",
    "ScheduleOffset",
    "Duration",
    "Cutoff",
    "AllowUnassociatedTargets",
    "Enabled",
];
const TARGET_FIELDS: [&str; 5] = [
    "Targets",
    "OwnerInformation",
    "Name",
    "Description",
    "ResourceType",
];
const TASK_FIELDS: [&str; 14] = [
    "Targets",
    "TaskArn",
    "ServiceRoleArn",
    "TaskType",
    "TaskParameters",
    "TaskInvocationParameters",
    "Priority",
    "MaxConcurrency",
    "MaxErrors",
    "LoggingInfo",
    "Name",
    "Description",
    "CutoffBehavior",
    "AlarmConfiguration",
];

fn missing(what: &str, id: &str) -> CloudError {
    error(
        "DoesNotExistException",
        format!("{what} {id} does not exist."),
    )
}

/// `cron(…)` with six or seven fields, `rate(…)` or `at(…)`.
fn check_schedule(s: &str) -> Result<(), CloudError> {
    let inner = |p: &str| s.strip_prefix(p).and_then(|r| r.strip_suffix(')'));
    let fine = if let Some(c) = inner("cron(") {
        (6..=7).contains(&c.split_whitespace().count())
    } else if let Some(r) = inner("rate(") {
        let mut parts = r.split_whitespace();
        parts
            .next()
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|n| n > 0)
            && parts
                .next()
                .is_some_and(|u| ["minute", "minutes", "hour", "hours", "day", "days"].contains(&u))
            && parts.next().is_none()
    } else {
        inner("at(").is_some_and(|a| a.len() >= 16 && a.contains('T'))
    };
    if !fine {
        return Err(invalid(format!("{s:?} is not a schedule expression.")));
    }
    Ok(())
}

fn check_window(w: &Value) -> Result<(), CloudError> {
    let name = required(w, "Name")?;
    if !(3..=128).contains(&name.len()) {
        return Err(invalid("Name must be 3 to 128 characters."));
    }
    check_schedule(required(w, "Schedule")?)?;
    let duration = w["Duration"]
        .as_i64()
        .filter(|d| (1..=24).contains(d))
        .ok_or_else(|| invalid("Duration must be between 1 and 24 hours."))?;
    let cutoff = w["Cutoff"]
        .as_i64()
        .filter(|c| (0..=23).contains(c))
        .ok_or_else(|| invalid("Cutoff must be between 0 and 23 hours."))?;
    if cutoff >= duration {
        return Err(invalid("Cutoff must be less than Duration."));
    }
    if !w["AllowUnassociatedTargets"].is_boolean() {
        return Err(invalid("AllowUnassociatedTargets is required."));
    }
    if let Some(offset) = w["ScheduleOffset"].as_i64() {
        if !(1..=6).contains(&offset) || !text(w, "Schedule").starts_with("cron(") {
            return Err(invalid(
                "ScheduleOffset is 1 to 6 days, with a cron schedule.",
            ));
        }
    }
    Ok(())
}

/// The new state of `held` after an update: `Replace` drops what the request leaves out.
fn updated(held: &Value, b: &Value, fields: &[&str], must: &[&str]) -> Result<Value, CloudError> {
    let mut out = held.clone();
    let replace = b["Replace"] == true;
    for k in must {
        if replace && b.get(*k).is_none_or(Value::is_null) {
            return Err(invalid(format!("{k} is required when Replace is true.")));
        }
    }
    for k in fields {
        match b.get(*k).filter(|v| !v.is_null()) {
            Some(v) => out[*k] = v.clone(),
            None => {
                if replace && !matches!(*k, "Enabled" | "ResourceType" | "TaskType") {
                    if let Some(o) = out.as_object_mut() {
                        o.remove(*k);
                    }
                }
            }
        }
    }
    Ok(out)
}

impl Ssm {
    fn window(&self, ctx: &RequestContext, b: &Value) -> Result<CrudRecord, CloudError> {
        let id = required(b, "WindowId")?;
        self.record(ctx, WINDOW, id)
            .ok_or_else(|| missing("Maintenance window", id))
    }

    /// A target or task of the window the request names.
    fn member(
        &self,
        ctx: &RequestContext,
        ty: &str,
        b: &Value,
        key: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.window(ctx, b)?;
        let id = required(b, key)?;
        self.record(ctx, ty, id)
            .filter(|r| r.body["WindowId"] == b["WindowId"])
            .ok_or_else(|| missing(if ty == TARGET { "Target" } else { "Task" }, id))
    }

    fn members(&self, ctx: &RequestContext, ty: &str, window: &Value) -> Vec<CrudRecord> {
        self.records(ctx, ty)
            .into_iter()
            .filter(|r| r.body["WindowId"] == *window)
            .collect()
    }

    fn check_target(target: &Value) -> Result<(), CloudError> {
        if !matches!(text(target, "ResourceType"), "INSTANCE" | "RESOURCE_GROUP") {
            return Err(invalid("ResourceType is INSTANCE or RESOURCE_GROUP."));
        }
        if list(&target["Targets"]).is_empty() {
            return Err(invalid("Targets is required."));
        }
        Ok(())
    }

    fn check_task(
        &self,
        ctx: &RequestContext,
        window: &Value,
        task: &Value,
    ) -> Result<(), CloudError> {
        let kind = text(task, "TaskType");
        if !matches!(
            kind,
            "RUN_COMMAND" | "AUTOMATION" | "STEP_FUNCTIONS" | "LAMBDA"
        ) {
            return Err(invalid(
                "TaskType is RUN_COMMAND, AUTOMATION, STEP_FUNCTIONS or LAMBDA.",
            ));
        }
        required(task, "TaskArn")?;
        if task["Priority"].as_i64().is_some_and(|p| p < 0) {
            return Err(invalid("Priority cannot be negative."));
        }
        for t in list(&task["Targets"]) {
            if t["Key"] != "WindowTargetIds" {
                continue;
            }
            for id in list(&t["Values"]) {
                let id = id.as_str().unwrap_or_default();
                self.record(ctx, TARGET, id)
                    .filter(|r| r.body["WindowId"] == *window)
                    .ok_or_else(|| missing("Target", id))?;
            }
        }
        Ok(())
    }

    fn task_view(task: &Value) -> Value {
        let mut out = task.clone();
        if let Some(o) = out.as_object_mut() {
            o.remove("_request");
        }
        out
    }

    pub(crate) fn maintenance_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Option<Value>, CloudError> {
        let b = &input.body;
        let out = match op {
            "CreateMaintenanceWindow" => {
                if let Some(id) = self.replayed(ctx, WINDOW, b)? {
                    return Ok(Some(json!({ "WindowId": id })));
                }
                let mut w = pick(b, &WINDOW_FIELDS);
                w["Enabled"] = json!(true);
                check_window(&w)?;
                let id = format!("mw-{}", self.hex(17));
                w["WindowId"] = json!(id);
                w["CreatedDate"] = self.now();
                w["ModifiedDate"] = self.now();
                w["_tags"] = json!(list(&b["Tags"]));
                w["_request"] = b.clone();
                self.insert(ctx, WINDOW, &id, w)?;
                json!({ "WindowId": id })
            }
            "GetMaintenanceWindow" => {
                let w = self.window(ctx, b)?.body;
                let mut out = pick(&w, &WINDOW_FIELDS);
                for k in ["WindowId", "CreatedDate", "ModifiedDate"] {
                    out[k] = w[k].clone();
                }
                out
            }
            "DescribeMaintenanceWindows" => {
                let wanted = filters(&b["Filters"], &["Name", "Enabled"])?;
                let found: Vec<Value> = self
                    .records(ctx, WINDOW)
                    .into_iter()
                    .filter(|r| {
                        wanted.iter().all(|(k, values)| {
                            values.iter().any(|v| match k.as_str() {
                                "Name" => r.body["Name"] == v.as_str(),
                                _ => r.body["Enabled"]
                                    .as_bool()
                                    .is_some_and(|e| v.eq_ignore_ascii_case(&e.to_string())),
                            })
                        })
                    })
                    .map(|r| {
                        let mut v = pick(&r.body, &WINDOW_FIELDS);
                        if let Some(o) = v.as_object_mut() {
                            o.remove("AllowUnassociatedTargets");
                        }
                        v["WindowId"] = r.body["WindowId"].clone();
                        v
                    })
                    .collect();
                page(input, "WindowIdentities", found, (10, 100))?
            }
            "UpdateMaintenanceWindow" => {
                let rec = self.window(ctx, b)?;
                let mut w = updated(
                    &rec.body,
                    b,
                    &WINDOW_FIELDS,
                    &[
                        "Name",
                        "Schedule",
                        "Duration",
                        "Cutoff",
                        "AllowUnassociatedTargets",
                    ],
                )?;
                check_window(&w)?;
                w["ModifiedDate"] = self.now();
                let mut out = pick(&w, &WINDOW_FIELDS);
                out["WindowId"] = w["WindowId"].clone();
                self.store(ctx, rec, w)?;
                out
            }
            "DeleteMaintenanceWindow" => {
                let rec = self.window(ctx, b)?;
                let id = rec.body["WindowId"].clone();
                for ty in [TARGET, TASK] {
                    for r in self.members(ctx, ty, &id) {
                        self.drop_record(ctx, ty, &r);
                    }
                }
                self.drop_record(ctx, WINDOW, &rec);
                json!({ "WindowId": id })
            }
            "RegisterTargetWithMaintenanceWindow" => {
                let window = self.window(ctx, b)?.body["WindowId"].clone();
                if let Some(id) = self.replayed(ctx, TARGET, b)? {
                    return Ok(Some(json!({ "WindowTargetId": id })));
                }
                let mut t = pick(b, &TARGET_FIELDS);
                Self::check_target(&t)?;
                let id = self.host.ids.uuid().to_string();
                t["WindowId"] = window;
                t["WindowTargetId"] = json!(id);
                t["_request"] = b.clone();
                self.insert(ctx, TARGET, &id, t)?;
                json!({ "WindowTargetId": id })
            }
            "DescribeMaintenanceWindowTargets" => {
                let window = self.window(ctx, b)?.body["WindowId"].clone();
                let wanted = filters(
                    &b["Filters"],
                    &["Type", "WindowTargetId", "OwnerInformation"],
                )?;
                let found: Vec<Value> = self
                    .members(ctx, TARGET, &window)
                    .into_iter()
                    .filter(|r| {
                        wanted.iter().all(|(k, values)| {
                            let field = match k.as_str() {
                                "Type" => "ResourceType",
                                other => other,
                            };
                            values.iter().any(|v| r.body[field] == v.as_str())
                        })
                    })
                    .map(|r| Self::task_view(&r.body))
                    .collect();
                page(input, "Targets", found, (10, 100))?
            }
            "UpdateMaintenanceWindowTarget" => {
                let rec = self.member(ctx, TARGET, b, "WindowTargetId")?;
                let t = updated(&rec.body, b, &TARGET_FIELDS, &["Targets"])?;
                Self::check_target(&t)?;
                let mut out = Self::task_view(&t);
                if let Some(o) = out.as_object_mut() {
                    o.remove("ResourceType");
                }
                self.store(ctx, rec, t)?;
                out
            }
            "DeregisterTargetFromMaintenanceWindow" => {
                let rec = self.member(ctx, TARGET, b, "WindowTargetId")?;
                let id = rec.body["WindowTargetId"].clone();
                let used = self
                    .members(ctx, TASK, &rec.body["WindowId"])
                    .iter()
                    .any(|task| {
                        list(&task.body["Targets"]).iter().any(|t| {
                            t["Key"] == "WindowTargetIds" && list(&t["Values"]).contains(&id)
                        })
                    });
                if used && b["Safe"] == true {
                    return Err(error(
                        "TargetInUseException",
                        "A task of the window uses the target.",
                    ));
                }
                let out = pick(&rec.body, &["WindowId", "WindowTargetId"]);
                self.drop_record(ctx, TARGET, &rec);
                out
            }
            "RegisterTaskWithMaintenanceWindow" => {
                let window = self.window(ctx, b)?.body["WindowId"].clone();
                if let Some(id) = self.replayed(ctx, TASK, b)? {
                    return Ok(Some(json!({ "WindowTaskId": id })));
                }
                let mut t = pick(b, &TASK_FIELDS);
                if t["Priority"].is_null() {
                    t["Priority"] = json!(1);
                }
                self.check_task(ctx, &window, &t)?;
                let id = self.host.ids.uuid().to_string();
                t["WindowId"] = window;
                t["WindowTaskId"] = json!(id);
                t["_request"] = b.clone();
                self.insert(ctx, TASK, &id, t)?;
                json!({ "WindowTaskId": id })
            }
            "DescribeMaintenanceWindowTasks" => {
                let window = self.window(ctx, b)?.body["WindowId"].clone();
                let wanted = filters(
                    &b["Filters"],
                    &["WindowTaskId", "TaskArn", "Priority", "TaskType"],
                )?;
                let found: Vec<Value> = self
                    .members(ctx, TASK, &window)
                    .into_iter()
                    .filter(|r| {
                        wanted.iter().all(|(k, values)| {
                            values.iter().any(|v| {
                                r.body[k] == v.as_str()
                                    || r.body[k].as_i64().is_some_and(|n| *v == n.to_string())
                            })
                        })
                    })
                    .map(|r| {
                        let mut v = Self::task_view(&r.body);
                        if let Some(o) = v.as_object_mut() {
                            if let Some(kind) = o.remove("TaskType") {
                                o.insert("Type".into(), kind);
                            }
                            o.remove("TaskInvocationParameters");
                        }
                        v
                    })
                    .collect();
                page(input, "Tasks", found, (10, 100))?
            }
            "UpdateMaintenanceWindowTask" => {
                let rec = self.member(ctx, TASK, b, "WindowTaskId")?;
                let t = updated(&rec.body, b, &TASK_FIELDS, &["TaskArn"])?;
                self.check_task(ctx, &rec.body["WindowId"], &t)?;
                let mut out = Self::task_view(&t);
                if let Some(o) = out.as_object_mut() {
                    o.remove("TaskType");
                }
                self.store(ctx, rec, t)?;
                out
            }
            "DeregisterTaskFromMaintenanceWindow" => {
                let rec = self.member(ctx, TASK, b, "WindowTaskId")?;
                let out = pick(&rec.body, &["WindowId", "WindowTaskId"]);
                self.drop_record(ctx, TASK, &rec);
                out
            }
            _ => return Ok(None),
        };
        Ok(Some(out))
    }
}
