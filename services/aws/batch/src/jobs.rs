//! Submitting, describing and stopping jobs.

use crate::definitions::{retry, timeout};
use crate::{page, refused, short, spec, tags, text, valid_name, Batch, Place};
use mcle_engine_compute::Compute;
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// The most children of one array job.
const MAX_ARRAY: u64 = 1000;

const STATUSES: [&str; 7] = [
    "SUBMITTED",
    "PENDING",
    "RUNNABLE",
    "STARTING",
    "RUNNING",
    "SUCCEEDED",
    "FAILED",
];

pub(crate) fn finished(job: &Value) -> bool {
    job["status"] == "SUCCEEDED" || job["status"] == "FAILED"
}

impl Batch {
    pub(crate) fn now_ms(&self) -> u64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as u64
    }

    pub(crate) fn job(&self, place: &Place, id: &str) -> Option<Value> {
        self.jobs.get(&place.sb, &place.key(id))
    }

    pub(crate) fn save_job(&self, place: &Place, job: &Value) -> Result<(), CloudError> {
        self.jobs
            .put(&place.sb, &place.key(text(&job["jobId"])), job)
    }

    pub(crate) fn all_jobs(&self, place: &Place) -> Vec<Value> {
        self.jobs
            .list(&place.sb, &place.prefix())
            .into_iter()
            .map(|(_, j)| j)
            .collect()
    }

    pub(crate) async fn submit_job(
        self: &Arc<Self>,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let place = Place::of(ctx);
        let name = text(&b["jobName"]);
        valid_name("jobName", name)?;
        for member in [
            "nodeOverrides",
            "eksPropertiesOverride",
            "ecsPropertiesOverride",
        ] {
            if !b[member].is_null() {
                return Err(refused(format!("MCLE does not support {member}")));
            }
        }
        retry(&b["retryStrategy"])?;
        timeout(&b["timeout"])?;
        if !Compute::of(&self.host).available() {
            return Err(Compute::unavailable());
        }
        let _guard = self.lock();
        let (_, queue) = self.queue(&place, &b["jobQueue"])?;
        if queue["state"] != "ENABLED" {
            return Err(refused(format!(
                "Job Queue {} is not enabled",
                text(&queue["jobQueueName"])
            )));
        }
        let (_, definition) = self.definition(&place, text(&b["jobDefinition"]))?;
        if definition["status"] != "ACTIVE" {
            return Err(refused("JobDefinition is not active"));
        }
        let fair = !queue["schedulingPolicyArn"].is_null();
        let share = text(&b["shareIdentifier"]);
        if fair && share.is_empty() {
            return Err(refused("shareIdentifier is required for this job queue"));
        }
        if !fair && (!share.is_empty() || !b["schedulingPriorityOverride"].is_null()) {
            return Err(refused(
                "shareIdentifier and schedulingPriorityOverride need a queue with a scheduling policy",
            ));
        }
        let mut parameters = definition["parameters"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        parameters.extend(b["parameters"].as_object().cloned().unwrap_or_default());
        let parameters = Value::Object(parameters);
        let container = spec::detail(
            &definition["containerProperties"],
            &b["containerOverrides"],
            &parameters,
        )?;

        let size = match &b["arrayProperties"]["size"] {
            Value::Null => None,
            v => Some(
                v.as_u64()
                    .filter(|n| (2..=MAX_ARRAY).contains(n))
                    .ok_or_else(|| {
                        refused(format!("MCLE runs array jobs of 2 to {MAX_ARRAY} children"))
                    })?,
            ),
        };
        let requirements = match &b["consumableResourcePropertiesOverride"] {
            Value::Null => &definition["consumableResourceProperties"],
            over => over,
        };
        let requirements = self.resolved_requirements(&place, requirements)?;
        let depends = self.dependencies(&place, &b["dependsOn"], size)?;

        let id = self.host.ids.uuid().to_string();
        let arn = place.arn(&format!("job/{id}"));
        let now = self.now_ms();
        let mut job = json!({
            "jobId": id,
            "jobName": name,
            "jobArn": arn,
            "jobQueue": queue["jobQueueArn"],
            "jobDefinition": definition["jobDefinitionArn"],
            "status": "SUBMITTED",
            "createdAt": now,
            "attempts": [],
            "dependsOn": depends.outer,
            "parameters": parameters,
            "container": container,
            "platformCapabilities": definition["platformCapabilities"],
            "tags": tags(&b["tags"], Map::new())?,
        });
        for (member, fallback) in [
            ("retryStrategy", &definition["retryStrategy"]),
            ("timeout", &definition["timeout"]),
            ("propagateTags", &definition["propagateTags"]),
        ] {
            let value = if b[member].is_null() {
                fallback
            } else {
                &b[member]
            };
            if !value.is_null() {
                job[member] = value.clone();
            }
        }
        if fair {
            job["shareIdentifier"] = json!(share);
            job["schedulingPriority"] = b["schedulingPriorityOverride"]
                .as_u64()
                .or_else(|| definition["schedulingPriority"].as_u64())
                .unwrap_or(0)
                .into();
        }
        if requirements["consumableResourceList"]
            .as_array()
            .is_some_and(|l| !l.is_empty())
        {
            job["consumableResourceProperties"] = requirements;
        }
        self.waiting.remember(&id, ctx.principal.clone());
        if let Some(size) = size {
            let mut previous: Option<String> = None;
            for index in 0..size {
                let mut child = job.clone();
                let child_id = format!("{id}:{index}");
                child["jobId"] = json!(child_id);
                child["jobArn"] = json!(place.arn(&format!("job/{child_id}")));
                child["arrayProperties"] = json!({"index": index});
                let mut waits: Vec<Value> = depends.outer.clone();
                for other in &depends.n_to_n {
                    waits.push(json!({"jobId": format!("{other}:{index}"), "type": "N_TO_N"}));
                }
                if depends.sequential {
                    if let Some(p) = &previous {
                        waits.push(json!({"jobId": p, "type": "SEQUENTIAL"}));
                    }
                }
                child["dependsOn"] = json!(waits);
                self.waiting.remember(&child_id, ctx.principal.clone());
                self.save_job(&place, &child)?;
                previous = Some(child_id);
            }
            job["arrayProperties"] = json!({"size": size});
        }
        self.save_job(&place, &job)?;
        Ok(json!({"jobName": name, "jobId": id, "jobArn": arn}))
    }

    fn dependencies(
        &self,
        place: &Place,
        v: &Value,
        size: Option<u64>,
    ) -> Result<Depends, CloudError> {
        let mut out = Depends::default();
        let list = v.as_array().cloned().unwrap_or_default();
        if list.len() > 20 {
            return Err(refused("a job can depend on at most 20 jobs"));
        }
        for entry in &list {
            let kind = text(&entry["type"]);
            let id = text(&entry["jobId"]);
            if kind == "SEQUENTIAL" && id.is_empty() {
                if size.is_none() {
                    return Err(refused("SEQUENTIAL dependencies are for array jobs"));
                }
                out.sequential = true;
                continue;
            }
            let Some(other) = self.job(place, id) else {
                return Err(refused(format!("Job {id} does not exist")));
            };
            match kind {
                "N_TO_N" => {
                    if size.is_none() || other["arrayProperties"]["size"].as_u64() != size {
                        return Err(refused(
                            "N_TO_N dependencies need two array jobs of the same size",
                        ));
                    }
                    out.n_to_n.push(id.to_string());
                }
                "" => out.outer.push(json!({"jobId": id})),
                _ => return Err(refused(format!("invalid dependency type {kind}"))),
            }
        }
        Ok(out)
    }

    /// A job as the API shows it; an array job's status comes from its children.
    fn view(&self, place: &Place, mut job: Value) -> Value {
        if let Some(size) = job["arrayProperties"]["size"].as_u64() {
            let mut summary: Map<String, Value> =
                STATUSES.iter().map(|s| (s.to_string(), json!(0))).collect();
            for child in self.children(place, text(&job["jobId"])) {
                if let Some(n) = summary.get_mut(text(&child["status"])) {
                    *n = json!(n.as_u64().unwrap_or(0) + 1);
                }
            }
            let count = |s: &str| summary.get(s).and_then(Value::as_u64).unwrap_or(0);
            let status = if count("SUCCEEDED") == size {
                "SUCCEEDED"
            } else if count("SUCCEEDED") + count("FAILED") == size {
                "FAILED"
            } else {
                "PENDING"
            };
            job["status"] = json!(status);
            job["arrayProperties"]["statusSummary"] = Value::Object(summary);
        }
        if let Some(all) = job.as_object_mut() {
            all.retain(|k, _| !k.starts_with('_'));
        }
        job
    }

    pub(crate) fn children(&self, place: &Place, id: &str) -> Vec<Value> {
        let mut out: Vec<Value> = self
            .jobs
            .list(&place.sb, &place.key(&format!("{id}:")))
            .into_iter()
            .map(|(_, j)| j)
            .collect();
        out.sort_by_key(|j| j["arrayProperties"]["index"].as_u64());
        out
    }

    pub(crate) fn describe_jobs(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let wanted = b["jobs"].as_array().cloned().unwrap_or_default();
        if wanted.len() > 100 {
            return Err(refused("DescribeJobs takes at most 100 jobs"));
        }
        let jobs: Vec<Value> = wanted
            .iter()
            .filter_map(|id| self.job(place, short(text(id), "job")))
            .map(|j| self.view(place, j))
            .collect();
        Ok(json!({ "jobs": jobs }))
    }

    pub(crate) fn list_jobs(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        if !text(&b["multiNodeJobId"]).is_empty() {
            return Err(refused("MCLE does not run multi-node jobs"));
        }
        let array = text(&b["arrayJobId"]);
        let queue = match b["jobQueue"].as_str() {
            Some(_) => Some(self.queue(place, &b["jobQueue"])?.1["jobQueueArn"].clone()),
            None if array.is_empty() => return Err(refused("jobQueue or arrayJobId is required")),
            None => None,
        };
        let filters = b["filters"].as_array().filter(|f| !f.is_empty());
        let status = b["jobStatus"].as_str().unwrap_or("RUNNING");
        if !STATUSES.contains(&status) {
            return Err(refused(format!("invalid jobStatus {status}")));
        }
        let candidates = match array.is_empty() {
            true => self.all_jobs(place),
            false => self.children(place, array),
        };
        let mut items = Vec::new();
        for job in candidates {
            if queue.as_ref().is_some_and(|q| job["jobQueue"] != *q)
                || (array.is_empty() && text(&job["jobId"]).contains(':'))
            {
                continue;
            }
            let job = self.view(place, job);
            let keep = match filters {
                Some(all) => {
                    let mut keep = true;
                    for f in all {
                        keep &= matches(&job, f)?;
                    }
                    keep
                }
                None => job["status"] == status,
            };
            if !keep {
                continue;
            }
            let mut summary = json!({});
            for member in [
                "jobArn",
                "jobId",
                "jobName",
                "createdAt",
                "status",
                "statusReason",
                "startedAt",
                "stoppedAt",
                "arrayProperties",
                "jobDefinition",
                "shareIdentifier",
                "schedulingPriority",
            ] {
                if !job[member].is_null() {
                    summary[member] = job[member].clone();
                }
            }
            if let Some(code) = job["container"].get("exitCode") {
                summary["container"] = json!({ "exitCode": code });
            }
            items.push((text(&job["jobId"]).to_string(), summary));
        }
        items.sort_by(|a, b| a.0.cmp(&b.0));
        page(b, "jobSummaryList", items)
    }

    /// `CancelJobs` and `TerminateJobs`: each job answers for itself.
    pub(crate) fn stop_jobs(
        &self,
        place: &Place,
        b: &Value,
        terminate: bool,
    ) -> Result<Value, CloudError> {
        let jobs = b["jobs"].as_array().cloned().unwrap_or_default();
        if jobs.is_empty() || jobs.len() > 50 {
            return Err(refused("jobs takes 1 to 50 job IDs"));
        }
        if text(&b["reason"]).is_empty() {
            return Err(refused("reason is required"));
        }
        let mut successful = Vec::new();
        let mut errors = Vec::new();
        for id in jobs {
            let one = json!({"jobId": id, "reason": b["reason"]});
            match self.stop_job(place, &one, terminate) {
                Ok(_) => successful.push(id),
                Err(e) => errors.push(json!({
                    "job": id, "code": "ClientException", "message": e.message,
                })),
            }
        }
        Ok(json!({"successful": successful, "errors": errors}))
    }

    pub(crate) fn stop_job(
        &self,
        place: &Place,
        b: &Value,
        terminate: bool,
    ) -> Result<Value, CloudError> {
        let reason = text(&b["reason"]);
        if reason.is_empty() {
            return Err(refused("reason is required"));
        }
        let id = text(&b["jobId"]);
        let _guard = self.lock();
        let Some(job) = self.job(place, id) else {
            return Err(refused(format!("Job {id} does not exist")));
        };
        let targets = match job["arrayProperties"]["size"].is_u64() {
            true => {
                let mut all = self.children(place, id);
                all.push(job);
                all
            }
            false => vec![job],
        };
        for mut job in targets {
            if finished(&job) {
                continue;
            }
            let running = job["status"] == "STARTING" || job["status"] == "RUNNING";
            // CancelJob leaves a job that has started alone.
            if running && !terminate {
                continue;
            }
            if terminate {
                job["isTerminated"] = json!(true);
            } else {
                job["isCancelled"] = json!(true);
            }
            job["statusReason"] = json!(reason);
            if running {
                job["_stop"] = json!(reason);
                Compute::of(&self.host).stop(&place.sb, &crate::scheduler::workload(place, &job));
            } else {
                job["status"] = json!("FAILED");
                job["stoppedAt"] = json!(self.now_ms());
            }
            self.save_job(place, &job)?;
        }
        Ok(json!({}))
    }
}

#[derive(Default)]
struct Depends {
    /// Jobs every child, or the job itself, waits for.
    outer: Vec<Value>,
    n_to_n: Vec<String>,
    sequential: bool,
}

/// One `ListJobs` filter.
fn matches(job: &Value, filter: &Value) -> Result<bool, CloudError> {
    let value = text(&filter["values"][0]);
    let like = |s: &str| match value.strip_suffix('*') {
        Some(start) => s.to_lowercase().starts_with(&start.to_lowercase()),
        None => s.eq_ignore_ascii_case(value),
    };
    let created = job["createdAt"].as_u64().unwrap_or(0);
    let time = || {
        value
            .parse::<u64>()
            .map_err(|_| refused("the filter value must be a time in milliseconds"))
    };
    Ok(match text(&filter["name"]) {
        "JOB_NAME" => like(text(&job["jobName"])),
        "JOB_DEFINITION" => {
            let arn = text(&job["jobDefinition"]);
            let named = short(arn, "job-definition");
            like(arn) || like(named) || like(named.split(':').next().unwrap_or_default())
        }
        "BEFORE_CREATED_AT" => created < time()?,
        "AFTER_CREATED_AT" => created > time()?,
        name => return Err(refused(format!("MCLE does not support the filter {name}"))),
    })
}
