//! Definitions that nothing executes: classifiers, security configurations, triggers and
//! workflows, and the runs of jobs and crawlers, of which there are none.

use crate::{copy, invalid, key, missing, page, text, Glue, CRAWLER, JOB};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

const CLASSIFIER: &str = "classifier";
const SECURITY: &str = "securityconfiguration";
pub(crate) const TRIGGER: &str = "trigger";
pub(crate) const WORKFLOW: &str = "workflow";

const CLASSIFIER_KINDS: [&str; 4] = [
    "GrokClassifier",
    "XMLClassifier",
    "JsonClassifier",
    "CsvClassifier",
];
const TRIGGER_MEMBERS: [&str; 5] = [
    "Description",
    "Schedule",
    "Predicate",
    "Actions",
    "EventBatchingCondition",
];
const WORKFLOW_MEMBERS: [&str; 3] = ["Description", "DefaultRunProperties", "MaxConcurrentRuns"];

fn required<'a>(body: &'a Value, k: &str) -> Result<&'a str, CloudError> {
    let v = text(body, k);
    if v.is_empty() || v.len() > 255 {
        return Err(invalid(format!("{k} must be 1 to 255 characters.")));
    }
    Ok(v)
}

/// The one classifier a request gives.
fn classifier_of(body: &Value) -> Result<(&'static str, &Value), CloudError> {
    let mut given = CLASSIFIER_KINDS
        .into_iter()
        .filter(|k| body[*k].is_object())
        .map(|k| (k, &body[k]));
    match (given.next(), given.next()) {
        (Some(one), None) => Ok(one),
        _ => Err(invalid("Give exactly one classifier.")),
    }
}

impl Glue {
    fn classifiers(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        match op {
            "CreateClassifier" => {
                let (kind, input) = classifier_of(body)?;
                let name = required(input, "Name")?;
                let mut c = input.clone();
                c["CreationTime"] = json!(self.now());
                c["LastUpdated"] = c["CreationTime"].clone();
                c["Version"] = json!(1);
                let record = json!({ kind: c });
                self.insert(
                    ctx,
                    CLASSIFIER,
                    name,
                    &record,
                    &format!("Classifier {name}"),
                )?;
                Ok(json!({}))
            }
            "UpdateClassifier" => {
                let (kind, input) = classifier_of(body)?;
                let name = required(input, "Name")?;
                let mut record = self.get(ctx, CLASSIFIER, name, &format!("Classifier {name}"))?;
                if !record[kind].is_object() {
                    return Err(invalid("A classifier cannot change its kind."));
                }
                for (k, v) in input.as_object().into_iter().flatten() {
                    record[kind][k.as_str()] = v.clone();
                }
                record[kind]["LastUpdated"] = json!(self.now());
                record[kind]["Version"] = json!(record[kind]["Version"].as_u64().unwrap_or(0) + 1);
                self.put(&ctx.sandbox, &key(ctx, CLASSIFIER, name), &record)?;
                Ok(json!({}))
            }
            "GetClassifiers" => page(body, "Classifiers", self.values(ctx, CLASSIFIER, "")),
            _ => {
                let name = required(body, "Name")?;
                let c = self.get(ctx, CLASSIFIER, name, &format!("Classifier {name}"))?;
                if op == "DeleteClassifier" {
                    self.delete(ctx, CLASSIFIER, name);
                    return Ok(json!({}));
                }
                Ok(json!({ "Classifier": c }))
            }
        }
    }

    fn security_configurations(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        match op {
            "CreateSecurityConfiguration" => {
                let name = required(body, "Name")?;
                if !body["EncryptionConfiguration"].is_object() {
                    return Err(invalid("EncryptionConfiguration is required."));
                }
                let now = self.now();
                let c = json!({
                    "Name": name, "CreatedTimeStamp": now,
                    "EncryptionConfiguration": body["EncryptionConfiguration"],
                });
                let what = format!("Security configuration {name}");
                self.insert(ctx, SECURITY, name, &c, &what)?;
                Ok(json!({"Name": name, "CreatedTimestamp": now}))
            }
            "GetSecurityConfigurations" => page(
                body,
                "SecurityConfigurations",
                self.values(ctx, SECURITY, ""),
            ),
            _ => {
                let name = required(body, "Name")?;
                let what = format!("Security configuration {name}");
                let c = self.get(ctx, SECURITY, name, &what)?;
                if op == "DeleteSecurityConfiguration" {
                    self.delete(ctx, SECURITY, name);
                    return Ok(json!({}));
                }
                Ok(json!({ "SecurityConfiguration": c }))
            }
        }
    }

    /// Checks a trigger's definition against its type and the jobs and crawlers it names.
    fn check_trigger(&self, ctx: &RequestContext, t: &Value) -> Result<(), CloudError> {
        let kind = text(t, "Type");
        if !matches!(kind, "SCHEDULED" | "CONDITIONAL" | "ON_DEMAND" | "EVENT") {
            return Err(invalid(format!("Unknown trigger type {kind}.")));
        }
        if (kind == "SCHEDULED") == text(t, "Schedule").is_empty() {
            return Err(invalid(
                "A Schedule belongs to a SCHEDULED trigger, which needs one.",
            ));
        }
        let conditions = t["Predicate"]["Conditions"].as_array();
        if (kind == "CONDITIONAL") != conditions.is_some_and(|c| !c.is_empty()) {
            return Err(invalid(
                "Conditions belong to a CONDITIONAL trigger, which needs them.",
            ));
        }
        let actions = t["Actions"].as_array().filter(|a| !a.is_empty());
        let actions = actions.ok_or_else(|| invalid("Actions are required."))?;
        for item in actions.iter().chain(conditions.into_iter().flatten()) {
            let job = item["JobName"].as_str();
            let crawler = item["CrawlerName"].as_str();
            match (job, crawler) {
                (Some(j), None) => {
                    self.get(ctx, JOB, j, &format!("Job {j}"))?;
                }
                (None, Some(c)) => {
                    self.get(ctx, CRAWLER, c, &format!("Crawler {c}"))?;
                }
                _ => return Err(invalid("Each action names one job or one crawler.")),
            }
        }
        Ok(())
    }

    fn trigger(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.get(ctx, TRIGGER, name, &format!("Trigger {name}"))
    }

    fn triggers(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        match op {
            "CreateTrigger" => {
                if body["StartOnCreation"] == true {
                    return Err(invalid(
                        "MCLE fires no triggers, so it cannot start one on creation.",
                    ));
                }
                let name = required(body, "Name")?;
                let mut t = json!({
                    "Name": name, "Type": body["Type"], "State": "CREATED",
                });
                copy(body, &mut t, &TRIGGER_MEMBERS);
                if let Some(w) = body["WorkflowName"].as_str() {
                    self.get(ctx, WORKFLOW, w, &format!("Workflow {w}"))?;
                    t["WorkflowName"] = json!(w);
                }
                self.check_trigger(ctx, &t)?;
                self.insert(ctx, TRIGGER, name, &t, &format!("Trigger {name}"))?;
                self.add_tags(
                    ctx,
                    &Self::arn(ctx, &format!("trigger/{name}")),
                    &body["Tags"],
                )?;
                Ok(json!({ "Name": name }))
            }
            "UpdateTrigger" => {
                let name = required(body, "Name")?;
                let mut t = self.trigger(ctx, name)?;
                copy(&body["TriggerUpdate"], &mut t, &TRIGGER_MEMBERS);
                self.check_trigger(ctx, &t)?;
                self.put(&ctx.sandbox, &key(ctx, TRIGGER, name), &t)?;
                Ok(json!({ "Trigger": t }))
            }
            "GetTrigger" => Ok(json!({ "Trigger": self.trigger(ctx, required(body, "Name")?)? })),
            "GetTriggers" => {
                let job = body["DependentJobName"].as_str();
                let all = self
                    .values(ctx, TRIGGER, "")
                    .into_iter()
                    .filter(|t| {
                        job.is_none_or(|j| {
                            t["Actions"]
                                .as_array()
                                .is_some_and(|a| a.iter().any(|x| x["JobName"] == j))
                        })
                    })
                    .collect();
                page(body, "Triggers", all)
            }
            // Nothing is ever activated, so stopping only records the state.
            "StopTrigger" => {
                let name = required(body, "Name")?;
                let mut t = self.trigger(ctx, name)?;
                t["State"] = json!("DEACTIVATED");
                self.put(&ctx.sandbox, &key(ctx, TRIGGER, name), &t)?;
                Ok(json!({ "Name": name }))
            }
            "StartTrigger" => {
                self.trigger(ctx, required(body, "Name")?)?;
                Err(crate::refused("StartTrigger"))
            }
            // Deleting a trigger that does not exist succeeds.
            _ => {
                let name = required(body, "Name")?;
                self.remove_named(ctx, TRIGGER, name);
                Ok(json!({ "Name": name }))
            }
        }
    }

    fn workflows(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        match op {
            "CreateWorkflow" => {
                let name = required(body, "Name")?;
                let now = self.now();
                let mut w = json!({"Name": name, "CreatedOn": now, "LastModifiedOn": now});
                copy(body, &mut w, &WORKFLOW_MEMBERS);
                self.insert(ctx, WORKFLOW, name, &w, &format!("Workflow {name}"))?;
                self.add_tags(
                    ctx,
                    &Self::arn(ctx, &format!("workflow/{name}")),
                    &body["Tags"],
                )?;
                Ok(json!({ "Name": name }))
            }
            "ListWorkflows" => {
                let names = self
                    .all(ctx, WORKFLOW, "")
                    .into_iter()
                    .map(|(n, _)| json!(n))
                    .collect();
                page(body, "Workflows", names)
            }
            "DeleteWorkflow" => {
                let name = required(body, "Name")?;
                self.remove_named(ctx, WORKFLOW, name);
                Ok(json!({ "Name": name }))
            }
            _ => {
                if body["IncludeGraph"] == true {
                    return Err(invalid("MCLE does not build workflow graphs."));
                }
                let name = required(body, "Name")?;
                let mut w = self.get(ctx, WORKFLOW, name, &format!("Workflow {name}"))?;
                if op == "UpdateWorkflow" {
                    copy(body, &mut w, &WORKFLOW_MEMBERS);
                    w["LastModifiedOn"] = json!(self.now());
                    self.put(&ctx.sandbox, &key(ctx, WORKFLOW, name), &w)?;
                    return Ok(json!({ "Name": name }));
                }
                Ok(json!({ "Workflow": w }))
            }
        }
    }

    pub(crate) fn definition_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        match op {
            "CreateClassifier" | "UpdateClassifier" | "GetClassifier" | "GetClassifiers"
            | "DeleteClassifier" => self.classifiers(ctx, op, body),
            "CreateSecurityConfiguration"
            | "GetSecurityConfiguration"
            | "GetSecurityConfigurations"
            | "DeleteSecurityConfiguration" => self.security_configurations(ctx, op, body),
            "CreateTrigger" | "UpdateTrigger" | "GetTrigger" | "GetTriggers" | "StartTrigger"
            | "StopTrigger" | "DeleteTrigger" => self.triggers(ctx, op, body),
            "CreateWorkflow" | "UpdateWorkflow" | "GetWorkflow" | "ListWorkflows"
            | "DeleteWorkflow" => self.workflows(ctx, op, body),
            // No run can be started, so a job has none and a crawler has made no crawl.
            "GetJobRuns" => {
                let name = required(body, "JobName")?;
                self.job(ctx, name)?;
                Ok(json!({"JobRuns": []}))
            }
            "GetJobRun" => {
                let name = required(body, "JobName")?;
                self.job(ctx, name)?;
                Err(missing(&format!("Job run {}", text(body, "RunId"))))
            }
            "ListCrawls" => {
                self.crawler(ctx, required(body, "CrawlerName")?)?;
                Ok(json!({"Crawls": []}))
            }
            name => Err(CloudError::not_implemented("glue", name)),
        }
    }
}
