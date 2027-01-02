//! Backup plans and the selections of resources assigned to them.

use crate::{add_tags, error, invalid, listing, missing, text, Backup, Record};
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Value};

const PLAN: &str = "plan";
const SELECTION: &str = "selection";

/// The members of `view` named here, as the list and create operations return them.
fn pick(view: &Value, members: &[&str]) -> Value {
    members
        .iter()
        .filter(|m| !view[**m].is_null())
        .map(|m| (m.to_string(), view[*m].clone()))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

const PLAN_SUMMARY: [&str; 6] = [
    "BackupPlanId",
    "BackupPlanArn",
    "CreationDate",
    "VersionId",
    "CreatorRequestId",
    "AdvancedBackupSettings",
];

impl Backup {
    fn plan(&self, ctx: &RequestContext, id: &str) -> Result<Record, CloudError> {
        self.get(ctx, PLAN, id)
            .ok_or_else(|| missing("Backup plan", id))
    }

    /// The plan document with an ID for each rule.
    fn document(&self, ctx: &RequestContext, given: &Value) -> Result<Value, CloudError> {
        let name = text(&given["BackupPlanName"]);
        if name.is_empty() {
            return Err(invalid("BackupPlanName is required"));
        }
        if !given["ScanSettings"].is_null() {
            return Err(invalid("MCLE does not scan backups"));
        }
        let mut doc = given.clone();
        let rules = doc["Rules"]
            .as_array_mut()
            .filter(|r| !r.is_empty())
            .ok_or_else(|| invalid("a plan needs at least one rule"))?;
        for rule in rules {
            if text(&rule["RuleName"]).is_empty() {
                return Err(invalid("each rule needs a RuleName"));
            }
            self.vault(ctx, text(&rule["TargetBackupVaultName"]))?;
            rule["RuleId"] = json!(self.host.ids.uuid().to_string());
        }
        Ok(doc)
    }

    fn create_plan(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let document = self.document(ctx, &b["BackupPlan"])?;
        let request = &b["CreatorRequestId"];
        let clash = self.all(ctx, PLAN).iter().any(|(_, p)| {
            p.view["BackupPlan"]["BackupPlanName"] == document["BackupPlanName"]
                || !request.is_null() && p.view["CreatorRequestId"] == *request
        });
        if clash {
            return Err(error(
                "AlreadyExistsException",
                "a backup plan with this name or CreatorRequestId already exists",
            ));
        }
        let id = self.host.ids.uuid().to_string();
        let mut r = Record {
            view: json!({
                "BackupPlanId": id,
                "BackupPlanArn": Self::arn(ctx, &format!("backup-plan:{id}")),
                "VersionId": self.host.ids.uuid().to_string(), "CreationDate": self.now(),
                "CreatorRequestId": request, "BackupPlan": document,
            }),
            ..Record::default()
        };
        if !b["BackupPlan"]["AdvancedBackupSettings"].is_null() {
            r.view["AdvancedBackupSettings"] = b["BackupPlan"]["AdvancedBackupSettings"].clone();
        }
        add_tags(&mut r.tags, &b["BackupPlanTags"])?;
        self.put(ctx, PLAN, &id, &r)?;
        Ok(pick(&r.view, &PLAN_SUMMARY))
    }

    fn update_plan(&self, ctx: &RequestContext, id: &str, b: &Value) -> Result<Value, CloudError> {
        let mut r = self.plan(ctx, id)?;
        r.view["BackupPlan"] = self.document(ctx, &b["BackupPlan"])?;
        r.view["VersionId"] = json!(self.host.ids.uuid().to_string());
        r.view["AdvancedBackupSettings"] = b["BackupPlan"]["AdvancedBackupSettings"].clone();
        self.put(ctx, PLAN, id, &r)?;
        Ok(pick(&r.view, &PLAN_SUMMARY))
    }

    fn selection(&self, ctx: &RequestContext, plan: &str, id: &str) -> Result<Record, CloudError> {
        self.get(ctx, SELECTION, id)
            .filter(|s| s.view["BackupPlanId"] == plan)
            .ok_or_else(|| missing("Backup selection", id))
    }

    fn create_selection(
        &self,
        ctx: &RequestContext,
        plan: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        self.plan(ctx, plan)?;
        let selection = &b["BackupSelection"];
        let name = text(&selection["SelectionName"]);
        if name.is_empty() || text(&selection["IamRoleArn"]).is_empty() {
            return Err(invalid("a selection needs SelectionName and IamRoleArn"));
        }
        let clash = self.all(ctx, SELECTION).iter().any(|(_, s)| {
            s.view["BackupPlanId"] == plan && s.view["BackupSelection"]["SelectionName"] == name
        });
        if clash {
            return Err(error(
                "AlreadyExistsException",
                format!("the plan already has a selection named {name}"),
            ));
        }
        let id = self.host.ids.uuid().to_string();
        let now = self.now();
        let r = Record {
            view: json!({
                "SelectionId": id, "BackupPlanId": plan, "CreationDate": now,
                "CreatorRequestId": b["CreatorRequestId"], "BackupSelection": selection,
            }),
            ..Record::default()
        };
        self.put(ctx, SELECTION, &id, &r)?;
        Ok(json!({ "SelectionId": id, "BackupPlanId": plan, "CreationDate": now }))
    }

    pub(crate) fn plan_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<Value, CloudError>> {
        let plan = input.param("BackupPlanId").unwrap_or_default();
        let selection = input.param("SelectionId").unwrap_or_default();
        let b = &input.body;
        Some(match op {
            "CreateBackupPlan" => self.create_plan(ctx, b),
            "UpdateBackupPlan" => self.update_plan(ctx, plan, b),
            "GetBackupPlan" => self.plan(ctx, plan).and_then(|r| {
                // Only the latest version is kept.
                match input.query("versionId") {
                    Some(v) if r.view["VersionId"] != v => Err(missing("Backup plan version", v)),
                    _ => Ok(r.view),
                }
            }),
            "ListBackupPlans" => {
                let items = self
                    .all(ctx, PLAN)
                    .into_iter()
                    .map(|(k, r)| {
                        let mut item = pick(&r.view, &PLAN_SUMMARY);
                        item["BackupPlanName"] = r.view["BackupPlan"]["BackupPlanName"].clone();
                        (k, item)
                    })
                    .collect();
                listing(input, "BackupPlansList", items)
            }
            "DeleteBackupPlan" => self.plan(ctx, plan).and_then(|r| {
                if self
                    .all(ctx, SELECTION)
                    .iter()
                    .any(|(_, s)| s.view["BackupPlanId"] == plan)
                {
                    return Err(error(
                        "InvalidRequestException",
                        "delete the plan's selections first",
                    ));
                }
                self.delete(ctx, PLAN, plan);
                let mut out = pick(&r.view, &["BackupPlanId", "BackupPlanArn", "VersionId"]);
                out["DeletionDate"] = json!(self.now());
                Ok(out)
            }),
            "CreateBackupSelection" => self.create_selection(ctx, plan, b),
            "GetBackupSelection" => self.selection(ctx, plan, selection).map(|r| r.view),
            "ListBackupSelections" => self.plan(ctx, plan).and_then(|_| {
                let items = self
                    .all(ctx, SELECTION)
                    .into_iter()
                    .filter(|(_, s)| s.view["BackupPlanId"] == plan)
                    .map(|(k, s)| {
                        let doc = &s.view["BackupSelection"];
                        let mut item = pick(
                            &s.view,
                            &[
                                "SelectionId",
                                "BackupPlanId",
                                "CreationDate",
                                "CreatorRequestId",
                            ],
                        );
                        item["SelectionName"] = doc["SelectionName"].clone();
                        item["IamRoleArn"] = doc["IamRoleArn"].clone();
                        (k, item)
                    })
                    .collect();
                listing(input, "BackupSelectionsList", items)
            }),
            "DeleteBackupSelection" => self.selection(ctx, plan, selection).map(|_| {
                self.delete(ctx, SELECTION, selection);
                json!({})
            }),
            _ => return None,
        })
    }
}
