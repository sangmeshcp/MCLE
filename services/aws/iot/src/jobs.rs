//! Jobs. Nothing runs them: devices take jobs over the IoT Jobs data plane and MQTT, which the
//! emulator does not serve, so an execution stays queued until it is canceled.

use crate::common::{
    all, check_name, compact, conflict, exists, invalid, load, missing, page, save, strings, Req, R,
};
use crate::Iot;
use serde_json::{json, Map, Value};

/// Settings that only matter once devices run jobs.
const REFUSED: [&str; 9] = [
    "abortConfig",
    "documentParameters",
    "documentSource",
    "jobExecutionsRetryConfig",
    "jobExecutionsRolloutConfig",
    "presignedUrlConfig",
    "schedulingConfig",
    "timeoutConfig",
    "destinationPackageVersions",
];

fn refuse_settings(body: &Value) -> R<()> {
    match REFUSED.iter().find(|k| !body[**k].is_null()) {
        Some(k) => Err(invalid(format!("MCLE does not support {k} on jobs"))),
        None => Ok(()),
    }
}

fn state_error(message: &str) -> mcle_sdk::CloudError {
    conflict("InvalidStateTransitionException", message)
}

fn executions(job: &Value) -> impl Iterator<Item = (&String, &Value)> {
    job["executions"].as_object().into_iter().flatten()
}

impl Iot {
    /// The job with the executions its targets now call for.
    fn job(&self, req: &Req, id: &str) -> R<Value> {
        let mut job = load(&self.jobs, req, id, "Job")?;
        let continuous = job["targetSelection"] == "CONTINUOUS";
        if job["status"] == "IN_PROGRESS" && continuous && self.expand(req, &mut job) {
            save(&self.jobs, req, id, &job)?;
        }
        Ok(job)
    }

    /// Queues an execution for each target thing that has none.
    fn expand(&self, req: &Req, job: &mut Value) -> bool {
        let mut things = Vec::new();
        for target in strings(&job["targets"]) {
            if let Some(thing) = target.strip_prefix(&req.arn("thing/")) {
                things.push(thing.to_string());
            } else if let Some(group) = target.strip_prefix(&req.arn("thinggroup/")) {
                things.extend(self.members(req, group, true));
            }
        }
        let now = self.now();
        let mut changed = false;
        for thing in things {
            if job["executions"][&thing].is_null() {
                job["executions"][&thing] = json!({
                    "status": "QUEUED", "queuedAt": now, "updatedAt": now,
                    "executionNumber": 1, "versionNumber": 1, "forceCanceled": false,
                });
                changed = true;
            }
        }
        changed
    }

    fn settle(job: &mut Value) {
        if job["status"] == "IN_PROGRESS"
            && job["targetSelection"] == "SNAPSHOT"
            && executions(job).all(|(_, e)| e["status"] != "QUEUED")
        {
            job["status"] = json!("COMPLETED");
            job["completedAt"] = job["updated"].clone();
        }
    }

    pub(crate) fn jobs_op(&self, req: &Req, op: &str) -> Option<R<Value>> {
        Some(match op {
            "CreateJob" => self.create_job(req),
            "DescribeJob" => self.describe_job(req),
            "GetJobDocument" => req
                .required("jobId")
                .and_then(|id| self.job(req, &id))
                .map(|j| json!({ "document": j["document"] })),
            "UpdateJob" => self.update_job(req),
            "CancelJob" => self.cancel_job(req),
            "DeleteJob" => self.delete_job(req),
            "ListJobs" => self.list_jobs(req),
            "DescribeJobExecution" => self.describe_execution(req),
            "ListJobExecutionsForJob" => self.executions_for_job(req),
            "ListJobExecutionsForThing" => self.executions_for_thing(req),
            "CancelJobExecution" => self.cancel_execution(req),
            "DeleteJobExecution" => self.delete_execution(req),
            _ => return None,
        })
    }

    fn job_ref(req: &Req, id: &str, job: &Value) -> Value {
        compact(json!({
            "jobArn": req.arn(&format!("job/{id}")),
            "jobId": id,
            "description": job["description"],
        }))
    }

    fn create_job(&self, req: &Req) -> R<Value> {
        let id = req.required("jobId")?;
        check_name("jobId", &id, 64, "")?;
        let body = req.body();
        refuse_settings(body)?;
        let document = match (body["document"].as_str(), body["jobTemplateArn"].as_str()) {
            (Some(d), None) => d.to_string(),
            (None, Some(arn)) => self.template_document(req, arn)?,
            _ => return Err(invalid("give exactly one of document and jobTemplateArn")),
        };
        if serde_json::from_str::<Value>(&document).is_err() || document.len() > 32_768 {
            return Err(invalid("document must be JSON of at most 32 KB"));
        }
        let targets = strings(&body["targets"]);
        if targets.is_empty() {
            return Err(invalid("targets is required"));
        }
        for target in &targets {
            if let Some(thing) = target.strip_prefix(&req.arn("thing/")) {
                load(&self.things, req, thing, "Thing")?;
            } else if let Some(group) = target.strip_prefix(&req.arn("thinggroup/")) {
                load(&self.groups, req, group, "Thing group")?;
            } else {
                return Err(invalid(format!("invalid target {target}")));
            }
        }
        let selection = body["targetSelection"].as_str().unwrap_or("SNAPSHOT");
        if !matches!(selection, "SNAPSHOT" | "CONTINUOUS") {
            return Err(invalid("targetSelection must be SNAPSHOT or CONTINUOUS"));
        }
        if self.jobs.get(&req.ctx.sandbox, &req.key(&id)).is_some() {
            return Err(exists(format!("Job {id} already exists")));
        }
        self.set_tags(req, &req.arn(&format!("job/{id}")), &body["tags"])?;
        let now = self.now();
        let mut job = json!({
            "document": document,
            "targets": targets,
            "targetSelection": selection,
            "description": body["description"],
            "namespaceId": body["namespaceId"],
            "status": "IN_PROGRESS",
            "created": now,
            "updated": now,
            "executions": {},
        });
        self.expand(req, &mut job);
        Self::settle(&mut job);
        save(&self.jobs, req, &id, &job)?;
        Ok(Self::job_ref(req, &id, &job))
    }

    fn describe_job(&self, req: &Req) -> R<Value> {
        let id = req.required("jobId")?;
        let job = self.job(req, &id)?;
        let count = |status: &str| {
            executions(&job)
                .filter(|(_, e)| e["status"] == status)
                .count()
        };
        let view = compact(json!({
            "jobArn": req.arn(&format!("job/{id}")),
            "jobId": id,
            "targetSelection": job["targetSelection"],
            "status": job["status"],
            "forceCanceled": job["forceCanceled"],
            "reasonCode": job["reasonCode"],
            "comment": job["comment"],
            "targets": job["targets"],
            "description": job["description"],
            "namespaceId": job["namespaceId"],
            "createdAt": job["created"],
            "lastUpdatedAt": job["updated"],
            "completedAt": job["completedAt"],
            "jobProcessDetails": {
                "numberOfQueuedThings": count("QUEUED"),
                "numberOfCanceledThings": count("CANCELED"),
                "numberOfSucceededThings": 0,
                "numberOfFailedThings": 0,
                "numberOfInProgressThings": 0,
                "numberOfRejectedThings": 0,
                "numberOfRemovedThings": 0,
                "numberOfTimedOutThings": 0,
            },
        }));
        Ok(json!({ "job": view }))
    }

    fn update_job(&self, req: &Req) -> R<Value> {
        let id = req.required("jobId")?;
        refuse_settings(req.body())?;
        let mut job = self.job(req, &id)?;
        if job["status"] != "IN_PROGRESS" {
            return Err(invalid("only a job in progress can be updated"));
        }
        if let Some(d) = req.body()["description"].as_str() {
            job["description"] = json!(d);
        }
        job["updated"] = json!(self.now());
        save(&self.jobs, req, &id, &job)?;
        Ok(json!({}))
    }

    fn cancel_job(&self, req: &Req) -> R<Value> {
        let id = req.required("jobId")?;
        let mut job = self.job(req, &id)?;
        if job["status"] == "IN_PROGRESS" {
            let now = self.now();
            job["status"] = json!("CANCELED");
            job["updated"] = json!(now);
            job["forceCanceled"] = json!(req.flag("force"));
            job["reasonCode"] = req.body()["reasonCode"].clone();
            job["comment"] = req.body()["comment"].clone();
            let mut done = Map::new();
            for (thing, e) in executions(&job) {
                let mut e = e.clone();
                if e["status"] == "QUEUED" {
                    e["status"] = json!("CANCELED");
                    e["updatedAt"] = json!(now);
                }
                done.insert(thing.clone(), e);
            }
            job["executions"] = Value::Object(done);
            save(&self.jobs, req, &id, &job)?;
        }
        Ok(Self::job_ref(req, &id, &job))
    }

    fn delete_job(&self, req: &Req) -> R<Value> {
        let id = req.required("jobId")?;
        let job = self.job(req, &id)?;
        if job["status"] == "IN_PROGRESS" && !req.flag("force") {
            return Err(state_error("the job is in progress; use force"));
        }
        self.jobs.delete(&req.ctx.sandbox, &req.key(&id));
        self.drop_tags(req, &req.arn(&format!("job/{id}")));
        Ok(json!({}))
    }

    fn list_jobs(&self, req: &Req) -> R<Value> {
        let status = req.arg("status");
        let selection = req.arg("targetSelection");
        let items = all(&self.jobs, req)
            .into_iter()
            .filter(|(_, j)| status.as_deref().is_none_or(|s| j["status"] == s))
            .filter(|(_, j)| {
                selection
                    .as_deref()
                    .is_none_or(|s| j["targetSelection"] == s)
            })
            .map(|(id, j)| {
                compact(json!({
                    "jobArn": req.arn(&format!("job/{id}")),
                    "jobId": id,
                    "targetSelection": j["targetSelection"],
                    "status": j["status"],
                    "createdAt": j["created"],
                    "lastUpdatedAt": j["updated"],
                    "completedAt": j["completedAt"],
                }))
            })
            .collect();
        page(req, "jobs", items, false)
    }

    /// The job, the thing's name and its execution of the job.
    fn execution(&self, req: &Req) -> R<(String, Value, String, Value)> {
        let id = req.required("jobId")?;
        let thing = req.required("thingName")?;
        let job = self.job(req, &id)?;
        let e = job["executions"][&thing].clone();
        let number = req.number("executionNumber")?;
        if e.is_null() || number.is_some_and(|n| e["executionNumber"].as_i64() != Some(n)) {
            return Err(missing(format!("{thing} has no such execution of {id}")));
        }
        Ok((id, job, thing, e))
    }

    fn describe_execution(&self, req: &Req) -> R<Value> {
        let (id, _, thing, e) = self.execution(req)?;
        Ok(json!({ "execution": {
            "jobId": id,
            "status": e["status"],
            "forceCanceled": e["forceCanceled"],
            "thingArn": req.arn(&format!("thing/{thing}")),
            "queuedAt": e["queuedAt"],
            "lastUpdatedAt": e["updatedAt"],
            "executionNumber": e["executionNumber"],
            "versionNumber": e["versionNumber"],
        }}))
    }

    fn summary(e: &Value) -> Value {
        json!({
            "status": e["status"],
            "queuedAt": e["queuedAt"],
            "lastUpdatedAt": e["updatedAt"],
            "executionNumber": e["executionNumber"],
        })
    }

    fn executions_for_job(&self, req: &Req) -> R<Value> {
        let job = self.job(req, &req.required("jobId")?)?;
        let status = req.arg("status");
        let items = executions(&job)
            .filter(|(_, e)| status.as_deref().is_none_or(|s| e["status"] == s))
            .map(|(thing, e)| {
                json!({ "thingArn": req.arn(&format!("thing/{thing}")),
                        "jobExecutionSummary": Self::summary(e) })
            })
            .collect();
        page(req, "executionSummaries", items, false)
    }

    fn executions_for_thing(&self, req: &Req) -> R<Value> {
        let (thing, _) = self.named_thing(req)?;
        let status = req.arg("status");
        let wanted = req.arg("jobId");
        let mut items = Vec::new();
        for (id, _) in all(&self.jobs, req) {
            if wanted.as_deref().is_some_and(|w| w != id) {
                continue;
            }
            let job = self.job(req, &id)?;
            let e = &job["executions"][&thing];
            if !e.is_null() && status.as_deref().is_none_or(|s| e["status"] == s) {
                items.push(json!({ "jobId": id, "jobExecutionSummary": Self::summary(e) }));
            }
        }
        page(req, "executionSummaries", items, false)
    }

    fn cancel_execution(&self, req: &Req) -> R<Value> {
        let (id, mut job, thing, mut e) = self.execution(req)?;
        if let Some(v) = req.number("expectedVersion")? {
            if e["versionNumber"].as_i64() != Some(v) {
                return Err(conflict(
                    "VersionConflictException",
                    "the expected version does not match",
                ));
            }
        }
        if e["status"] != "QUEUED" {
            return Err(state_error("the execution has already ended"));
        }
        if !req.body()["statusDetails"].is_null() {
            return Err(invalid("MCLE does not support statusDetails"));
        }
        let now = self.now();
        e["status"] = json!("CANCELED");
        e["updatedAt"] = json!(now);
        e["forceCanceled"] = json!(req.flag("force"));
        job["executions"][&thing] = e;
        job["updated"] = json!(now);
        Self::settle(&mut job);
        save(&self.jobs, req, &id, &job)?;
        Ok(json!({}))
    }

    fn delete_execution(&self, req: &Req) -> R<Value> {
        req.required("executionNumber")?;
        let (id, mut job, thing, e) = self.execution(req)?;
        if e["status"] == "QUEUED" && !req.flag("force") {
            return Err(state_error("the execution is queued; use force"));
        }
        if let Some(o) = job["executions"].as_object_mut() {
            o.remove(&thing);
        }
        // A continuous job would queue it again.
        job["targets"] = json!(strings(&job["targets"])
            .into_iter()
            .filter(|t| t != &req.arn(&format!("thing/{thing}")))
            .collect::<Vec<_>>());
        save(&self.jobs, req, &id, &job)?;
        Ok(json!({}))
    }
}
