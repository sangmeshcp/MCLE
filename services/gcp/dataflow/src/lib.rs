#![forbid(unsafe_code)]
//! Dataflow jobs and template launches as records. No pipeline runs.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::aip::{exists, invalid, not_found, precondition};
use mcle_cloud_gcp::{lists, query, ts};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const DEFAULT_LOCATION: &str = "us-central1";

pub struct Dataflow {
    /// Jobs by `projects/<p>/locations/<l>/jobs/<id>`.
    jobs: Store<Value>,
    /// Held while a name is checked and taken, and while a job changes state.
    lock: Mutex<()>,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Dataflow {
        jobs: Store::new(host.state.clone(), "gcp-dataflow-jobs"),
        lock: Mutex::new(()),
        host: host.clone(),
    })
}

fn finished(job: &Value) -> bool {
    matches!(
        job["currentState"].as_str(),
        Some("JOB_STATE_CANCELLED" | "JOB_STATE_DRAINED" | "JOB_STATE_DONE" | "JOB_STATE_FAILED")
    )
}

fn check_name(name: &str) -> Result<(), CloudError> {
    let ok = (1..=1024).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    ok.then_some(())
        .ok_or_else(|| invalid(format!("Invalid job name '{name}'.")))
}

fn location(input: &OpInput) -> Option<String> {
    input
        .param("location")
        .or_else(|| query(input, "location"))
        .filter(|l| !l.is_empty())
        .map(str::to_string)
}

impl Dataflow {
    /// The jobs of a project, in one location or in all.
    fn jobs(&self, sb: &SandboxId, project: &str, location: Option<&str>) -> Vec<(String, Value)> {
        let prefix = match location {
            Some(l) => format!("projects/{project}/locations/{l}/jobs/"),
            None => format!("projects/{project}/locations/"),
        };
        let mut jobs = self.jobs.list(sb, &prefix);
        jobs.sort_by(|a, b| a.0.cmp(&b.0));
        jobs
    }

    fn find(&self, ctx: &RequestContext, input: &OpInput) -> Result<(String, Value), CloudError> {
        let project = input.param("projectId").unwrap_or_default();
        let id = input.param("jobId").unwrap_or_default();
        self.jobs(&ctx.sandbox, project, location(input).as_deref())
            .into_iter()
            .find(|(_, job)| job["id"] == id)
            .ok_or_else(|| not_found(id))
    }

    /// Stores a new job made of `body`, whose name must not be taken by a running one.
    fn launch(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        mut body: Value,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let project = input.param("projectId").unwrap_or_default();
        let location = location(input)
            .or_else(|| body["location"].as_str().map(str::to_string))
            .unwrap_or_else(|| DEFAULT_LOCATION.into());
        let name = body["name"].as_str().unwrap_or_default().to_string();
        check_name(&name)?;
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let running = self
            .jobs(sb, project, Some(&location))
            .iter()
            .any(|(_, job)| job["name"] == name.as_str() && !finished(job));
        if running {
            return Err(exists(&name));
        }
        let now = self.host.clock.now();
        let id = format!(
            "{:04}-{:02}-{:02}_{:02}_{:02}_{:02}-{}",
            now.year(),
            u8::from(now.month()),
            now.day(),
            now.hour(),
            now.minute(),
            now.second(),
            self.host.ids.hex(16)
        );
        body["id"] = json!(id);
        body["projectId"] = json!(project);
        body["location"] = json!(location);
        if body["type"].is_null() {
            body["type"] = json!("JOB_TYPE_BATCH");
        }
        body["currentState"] = json!("JOB_STATE_RUNNING");
        body["currentStateTime"] = json!(ts(now));
        body["createTime"] = json!(ts(now));
        body["startTime"] = json!(ts(now));
        let key = format!("projects/{project}/locations/{location}/jobs/{id}");
        self.jobs.put(sb, &key, &body)?;
        Ok(body)
    }

    /// The job a template launch describes.
    fn from_template(
        name: &Value,
        template: &str,
        parameters: &Value,
        environment: &Value,
    ) -> Result<Value, CloudError> {
        if template.is_empty() {
            return Err(invalid("The template's Cloud Storage path is required."));
        }
        if !template.starts_with("gs://") {
            return Err(invalid("The template path must be a gs:// URI."));
        }
        // The options a launched pipeline reports, which clients read back.
        let mut options = parameters.as_object().cloned().unwrap_or_default();
        options.insert("templateLocation".into(), json!(template));
        if let Some(temp) = environment["tempLocation"].as_str() {
            options.insert("tempLocation".into(), json!(temp));
        }
        Ok(json!({
            "name": name,
            "environment": {"userAgent": {}, "sdkPipelineOptions": {"options": options}},
            "labels": environment["additionalUserLabels"],
            "jobMetadata": {"userDisplayProperties": {"template": template}},
        }))
    }

    /// Only the requested state of a job can be changed.
    fn update(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let (key, mut job) = self.find(ctx, input)?;
        let state = match input.body["requestedState"].as_str() {
            Some("JOB_STATE_CANCELLED") => "JOB_STATE_CANCELLED",
            Some("JOB_STATE_DRAINED") => "JOB_STATE_DRAINED",
            _ => {
                return Err(invalid(
                    "MCLE updates a job's requestedState to cancelled or drained only.",
                ))
            }
        };
        if finished(&job) {
            return Err(precondition("The job has already finished."));
        }
        job["requestedState"] = json!(state);
        job["currentState"] = json!(state);
        job["currentStateTime"] = json!(ts(self.host.clock.now()));
        self.jobs.put(&ctx.sandbox, &key, &job)?;
        Ok(job)
    }

    fn list(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let project = input.param("projectId").unwrap_or_default();
        let filter = query(input, "filter").unwrap_or_default().to_string();
        let wanted = query(input, "name").unwrap_or_default();
        let keep: fn(&Value) -> bool = match filter.as_str() {
            "" | "ALL" | "UNKNOWN" => |_| true,
            "ACTIVE" => |job| !finished(job),
            "TERMINATED" => finished,
            _ => return Err(invalid(format!("Unknown filter '{filter}'."))),
        };
        let jobs = self
            .jobs(&ctx.sandbox, project, location(input).as_deref())
            .into_iter()
            .map(|(_, job)| job)
            .filter(|job| keep(job) && (wanted.is_empty() || job["name"] == wanted))
            .collect();
        // `filter` is this list's own enum, not an expression.
        let mut paging = input.clone();
        paging.query.retain(|(k, _)| k != "filter");
        lists::page(&paging, "jobs", jobs)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Dataflow {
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
        let name = meta.name;
        let body = &input.body;
        let templates = name.contains(".templates.");
        Ok(OpOutput::json(match name.rsplit_once('.') {
            Some((_, "launch")) if name.contains("flexTemplates") => {
                let launch = &body["launchParameter"];
                let spec = launch["containerSpecGcsPath"].as_str().unwrap_or_default();
                let job = Self::from_template(
                    &launch["jobName"],
                    spec,
                    &launch["parameters"],
                    &launch["environment"],
                )?;
                if body["validateOnly"] == true {
                    json!({})
                } else {
                    json!({"job": self.launch(ctx, &input, job)?})
                }
            }
            Some((_, "launch")) => {
                if query(&input, "dynamicTemplate.gcsPath").is_some() {
                    return Err(invalid("MCLE does not support dynamic templates."));
                }
                let job = Self::from_template(
                    &body["jobName"],
                    query(&input, "gcsPath").unwrap_or_default(),
                    &body["parameters"],
                    &body["environment"],
                )?;
                if query(&input, "validateOnly") == Some("true") {
                    json!({})
                } else {
                    json!({"job": self.launch(ctx, &input, job)?})
                }
            }
            Some((_, "create")) if templates => {
                let mut job = Self::from_template(
                    &body["jobName"],
                    body["gcsPath"].as_str().unwrap_or_default(),
                    &body["parameters"],
                    &body["environment"],
                )?;
                job["location"] = body["location"].clone();
                self.launch(ctx, &input, job)?
            }
            Some((_, "create")) => {
                if query(&input, "replaceJobId").is_some() {
                    return Err(invalid("MCLE does not support replacing a job."));
                }
                if !body.is_object() {
                    return Err(invalid("A job is required."));
                }
                let mut job = body.clone();
                if let Some(o) = job.as_object_mut() {
                    o.remove("requestedState");
                }
                self.launch(ctx, &input, job)?
            }
            Some((_, "get")) => self.find(ctx, &input)?.1,
            Some((_, "update")) => self.update(ctx, &input)?,
            Some((_, "getMetrics")) => {
                self.find(ctx, &input)?;
                json!({"metricTime": ts(self.host.clock.now()), "metrics": []})
            }
            Some((head, "list")) if head.ends_with("messages") => {
                self.find(ctx, &input)?;
                json!({})
            }
            Some((_, "list" | "aggregated")) => self.list(ctx, &input)?,
            _ => return Err(CloudError::not_implemented("dataflow", name)),
        }))
    }
}
