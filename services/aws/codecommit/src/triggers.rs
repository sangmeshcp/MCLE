//! Repository triggers: SNS topics and Lambda functions told of branch changes.

use crate::common::*;
use crate::repo::check_branch;
use mcle_cloud_aws::targets::{self, Call};
use mcle_sdk::{CloudId, Principal, SandboxId};
use serde_json::{json, Value};

const EVENTS: [&str; 4] = [
    "all",
    "createReference",
    "updateReference",
    "deleteReference",
];

pub struct Delivery {
    sandbox: SandboxId,
    account: String,
    repo_arn: String,
    destination: String,
    name: String,
    message: Value,
}

fn service_of(arn: &str) -> &str {
    arn.split(':').nth(2).unwrap_or_default()
}

fn check(trigger: &Value) -> R<()> {
    let name = text(trigger, "name")
        .filter(|n| !n.is_empty())
        .ok_or_else(|| {
            fail(
                "RepositoryTriggerNameRequiredException",
                "a trigger needs a name",
            )
        })?;
    if name.len() > 100 {
        return Err(fail(
            "InvalidRepositoryTriggerNameException",
            "name too long",
        ));
    }
    let arn = text(trigger, "destinationArn")
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            fail(
                "RepositoryTriggerDestinationArnRequiredException",
                "a trigger needs a destinationArn",
            )
        })?;
    if !matches!(service_of(arn), "sns" | "lambda") {
        return Err(fail(
            "InvalidRepositoryTriggerDestinationArnException",
            "the destination must be an SNS topic or a Lambda function",
        ));
    }
    if text(trigger, "customData").is_some_and(|c| c.len() > 1000) {
        return Err(fail(
            "InvalidRepositoryTriggerCustomDataException",
            "customData is too long",
        ));
    }
    let branches = trigger["branches"].as_array();
    if branches.is_some_and(|b| b.len() > 10) {
        return Err(fail(
            "MaximumBranchesExceededException",
            "a trigger names at most 10 branches",
        ));
    }
    for b in branches.into_iter().flatten() {
        check_branch(b.as_str().unwrap_or_default())?;
    }
    let events = trigger["events"]
        .as_array()
        .filter(|e| !e.is_empty())
        .ok_or_else(|| {
            fail(
                "RepositoryTriggerEventsListRequiredException",
                "a trigger needs events",
            )
        })?;
    let bad = events
        .iter()
        .any(|e| !e.as_str().is_some_and(|e| EVENTS.contains(&e)));
    if bad || (events.len() > 1 && events.iter().any(|e| e == "all")) {
        return Err(fail(
            "InvalidRepositoryTriggerEventsException",
            "Invalid events",
        ));
    }
    Ok(())
}

impl Stores {
    fn delivery(&self, req: &Req, repo: &Repo, trigger: &Value, reference: Value) -> Delivery {
        let record = json!({
            "awsRegion": req.region,
            "eventSource": "aws:codecommit",
            "eventSourceARN": req.arn(&repo.name),
            "eventId": self.host.ids.uuid().to_string(),
            "eventName": "ReferenceChanges",
            "eventTriggerName": trigger["name"],
            "eventTriggerConfigId": repo.triggers_id,
            "eventVersion": "1.0",
            "userIdentityARN": req.caller(),
            "customData": trigger["customData"],
            "codecommit": { "references": [reference] },
        });
        Delivery {
            sandbox: req.ctx.sandbox.clone(),
            account: req.account.clone(),
            repo_arn: req.arn(&repo.name),
            destination: trigger["destinationArn"]
                .as_str()
                .unwrap_or_default()
                .into(),
            name: trigger["name"].as_str().unwrap_or_default().into(),
            message: json!({ "Records": [record] }),
        }
    }

    /// Queues the triggers that a branch moving from `old` to `new` sets off.
    pub fn fire(&self, req: &Req, repo: &Repo, branch: &str, old: Option<&str>, new: Option<&str>) {
        let (event, reference) = match (old, new) {
            (None, Some(c)) => (
                "createReference",
                json!({ "commit": c, "ref": format!("refs/heads/{branch}"), "created": true }),
            ),
            (Some(c), None) => (
                "deleteReference",
                json!({ "commit": c, "ref": format!("refs/heads/{branch}"), "deleted": true }),
            ),
            (Some(_), Some(c)) => (
                "updateReference",
                json!({ "commit": c, "ref": format!("refs/heads/{branch}") }),
            ),
            (None, None) => return,
        };
        for t in &repo.triggers {
            let listed = |member: &str, want: &str| {
                let items = t[member].as_array();
                items.is_none_or(|i| i.is_empty() || i.iter().any(|v| v == want || v == "all"))
            };
            if listed("events", event) && listed("branches", branch) {
                let d = self.delivery(req, repo, t, reference.clone());
                self.owed.lock().unwrap_or_else(|p| p.into_inner()).push(d);
            }
        }
    }

    /// Sends one notification as the CodeCommit service.
    pub async fn send(&self, d: Delivery) -> Result<(), String> {
        let call = if service_of(&d.destination) == "sns" {
            let body = json!({
                "TopicArn": d.destination,
                "Message": d.message.to_string(),
            });
            Call::new("sns", "Publish", body)
        } else {
            let mut call = targets::lambda_call(&d.destination, &d.message);
            call.headers
                .push(("x-amz-invocation-type".into(), "Event".into()));
            call
        };
        let who = targets::As {
            sandbox: &d.sandbox,
            principal: Principal {
                cloud: Some(CloudId::AWS),
                id: "codecommit.amazonaws.com".into(),
                kind: "service".into(),
                access_key: None,
                account: Some(d.account.clone()),
                region: None,
                claims: json!({ "service": "codecommit" }),
            },
            origin: targets::resource_id(&d.repo_arn),
            depth: 1,
        };
        match targets::invoke(&self.host, who, &d.destination, call).await {
            Ok(out) => match targets::undelivered(&out) {
                None => Ok(()),
                Some(why) => Err(format!("{}: {why}", d.name)),
            },
            Err(e) => Err(format!("{}: {}", d.name, targets::error_text(&e).1)),
        }
    }

    pub fn put_triggers(&self, req: &Req, body: &Value) -> R<Value> {
        let mut repo = self.repo(req, body)?;
        let triggers = body["triggers"].as_array().ok_or_else(|| {
            fail(
                "RepositoryTriggersListRequiredException",
                "triggers is required",
            )
        })?;
        if triggers.len() > 10 {
            return Err(fail(
                "MaximumRepositoryTriggersExceededException",
                "at most 10 triggers",
            ));
        }
        let mut names = std::collections::BTreeSet::new();
        for t in triggers {
            check(t)?;
            if !names.insert(t["name"].as_str()) {
                return Err(fail(
                    "InvalidRepositoryTriggerNameException",
                    "trigger names must be unique",
                ));
            }
        }
        repo.triggers = triggers.clone();
        repo.triggers_id = self.host.ids.uuid().to_string();
        self.save_repo(req, &repo)?;
        Ok(json!({ "configurationId": repo.triggers_id }))
    }

    pub fn get_triggers(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        Ok(json!({ "configurationId": repo.triggers_id, "triggers": repo.triggers }))
    }

    pub async fn test_triggers(&self, req: &Req<'_>, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        let triggers = body["triggers"]
            .as_array()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                fail(
                    "RepositoryTriggersListRequiredException",
                    "triggers is required",
                )
            })?;
        for t in triggers {
            check(t)?;
        }
        let branch = repo.default_branch.clone().unwrap_or_default();
        let head = self.branch_head(req, &repo, &branch).unwrap_or_default();
        let (mut passed, mut failed) = (Vec::new(), Vec::new());
        for t in triggers {
            let reference = json!({ "commit": head, "ref": format!("refs/heads/{branch}") });
            match self.send(self.delivery(req, &repo, t, reference)).await {
                Ok(()) => passed.push(t["name"].clone()),
                Err(why) => failed.push(json!({
                    "trigger": t["name"], "failureMessage": why,
                })),
            }
        }
        Ok(json!({ "successfulExecutions": passed, "failedExecutions": failed }))
    }
}
