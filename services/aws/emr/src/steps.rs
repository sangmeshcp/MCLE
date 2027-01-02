//! Steps: their records, and with `--sidecars` the spark-submit containers that run them.

use crate::{invalid, list, page, refused, role_arn, terminated, text, Emr, Place, MAX_STEPS};
use mcle_cloud_aws::workload::{self, Identity};
use mcle_engine_compute::{
    spark, Compute, ComputeEngine, InstanceStatus, Observer, Restart, WorkloadSpec,
};
use mcle_sdk::{CloudError, Host, RequestContext};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

/// What a pending step says where nothing can run it.
const NOTHING_RUNS: &str =
    "Nothing runs behind this cluster: start MCLE with --sidecars <docker|podman> to run steps.";
const MEMORY_MB: u32 = 2048;
const MAX_LOG: usize = 4 * 1024 * 1024;

pub(crate) fn available(host: &Host) -> bool {
    Compute::of(host).available()
}

pub(crate) fn concurrency(v: &Value) -> Result<u64, CloudError> {
    v.as_u64()
        .filter(|n| (1..=256).contains(n))
        .ok_or_else(|| refused("StepConcurrencyLevel must be between 1 and 256."))
}

/// Refuses configurations that would change how a step runs and that MCLE does not apply.
pub(crate) fn check_configurations(configurations: &Value) -> Result<(), CloudError> {
    let other = list(configurations)
        .iter()
        .find(|c| c["Classification"] != "spark-defaults");
    match other {
        None => Ok(()),
        Some(c) => Err(refused(format!(
            "MCLE applies only the spark-defaults classification to steps, not {}; without \
             --sidecars configurations are recorded.",
            text(&c["Classification"])
        ))),
    }
}

fn workload(place: &Place, cluster: &str, step: &str) -> String {
    format!("emr/{}/{}/{cluster}/{step}", place.account, place.region)
}

fn state(step: &Value) -> &str {
    text(&step["Status"]["State"])
}

fn open(step: &Value) -> bool {
    matches!(state(step), "PENDING" | "RUNNING")
}

fn public(step: &Value) -> Value {
    let mut out = step.clone();
    if let Some(o) = out.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    out
}

impl Emr {
    pub(crate) fn new_step(&self, config: &Value, role: &str) -> Result<Value, CloudError> {
        let name = text(&config["Name"]);
        if name.is_empty() || name.len() > 256 {
            return Err(refused("A step needs a Name of at most 256 characters."));
        }
        let jar = &config["HadoopJarStep"];
        if text(&jar["Jar"]).is_empty() {
            return Err(refused("A step needs HadoopJarStep.Jar."));
        }
        let action = config["ActionOnFailure"]
            .as_str()
            .unwrap_or("TERMINATE_CLUSTER");
        if ![
            "TERMINATE_JOB_FLOW",
            "TERMINATE_CLUSTER",
            "CANCEL_AND_WAIT",
            "CONTINUE",
        ]
        .contains(&action)
        {
            return Err(refused(format!("ActionOnFailure {action} is not valid.")));
        }
        let properties: serde_json::Map<String, Value> = list(&jar["Properties"])
            .iter()
            .map(|p| (text(&p["Key"]).to_string(), p["Value"].clone()))
            .collect();
        let mut step = json!({
            "Id": self.id("s"), "Name": name, "ActionOnFailure": action,
            "Config": {"Jar": jar["Jar"], "Properties": properties, "Args": list(&jar["Args"])},
            "Status": {"State": "PENDING", "StateChangeReason": {},
                       "Timeline": {"CreationDateTime": self.now()}},
        });
        if let Some(main) = jar["MainClass"].as_str() {
            step["Config"]["MainClass"] = json!(main);
        }
        if !available(&self.host) {
            step["Status"]["StateChangeReason"] = json!({"Message": NOTHING_RUNS});
        }
        if !role.is_empty() {
            step["ExecutionRoleArn"] = json!(role);
        }
        Ok(step)
    }

    pub(crate) async fn add_steps(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let place = Place::of(ctx);
        let role = text(&body["ExecutionRoleArn"]);
        if !role.is_empty() {
            mcle_cloud_aws::targets::pass_role(
                &self.host,
                ctx,
                role,
                "elasticmapreduce.amazonaws.com",
            )
            .await?;
        }
        let configs = list(&body["Steps"]);
        if configs.is_empty() || configs.len() > MAX_STEPS {
            return Err(refused(format!("A request takes 1 to {MAX_STEPS} steps.")));
        }
        let new: Vec<Value> = configs
            .iter()
            .map(|c| self.new_step(c, role))
            .collect::<Result<_, _>>()?;
        let ids: Vec<Value> = new.iter().map(|s| s["Id"].clone()).collect();
        let _guard = self.lock();
        let mut cluster = self.live(&place, text(&body["JobFlowId"]))?;
        let mut steps = list(&cluster["_steps"]).to_vec();
        if steps.iter().filter(|s| open(s)).count() + new.len() > MAX_STEPS {
            return Err(refused(format!(
                "A cluster holds at most {MAX_STEPS} pending and running steps."
            )));
        }
        steps.extend(new);
        cluster["_steps"] = json!(steps);
        self.save(&place, &cluster)?;
        Ok(json!({ "StepIds": ids }))
    }

    pub(crate) fn modify_cluster(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        if !body["ExtendedSupport"].is_null() {
            return Err(refused("MCLE does not keep extended support settings."));
        }
        let _guard = self.lock();
        let mut cluster = self.live(place, text(&body["ClusterId"]))?;
        if !body["StepConcurrencyLevel"].is_null() {
            cluster["StepConcurrencyLevel"] = json!(concurrency(&body["StepConcurrencyLevel"])?);
            self.save(place, &cluster)?;
        }
        Ok(json!({"StepConcurrencyLevel": cluster["StepConcurrencyLevel"]}))
    }

    pub(crate) fn list_steps(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let cluster = self.cluster(place, text(&body["ClusterId"]))?;
        let states = list(&body["StepStates"]);
        let ids = list(&body["StepIds"]);
        // Newest first, as EMR lists them.
        let steps = list(&cluster["_steps"])
            .iter()
            .rev()
            .filter(|s| states.is_empty() || states.contains(&s["Status"]["State"]))
            .filter(|s| ids.is_empty() || ids.contains(&s["Id"]))
            .map(public)
            .collect();
        page(body, "Steps", steps)
    }

    pub(crate) fn describe_step(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let cluster = self.cluster(place, text(&body["ClusterId"]))?;
        let id = text(&body["StepId"]);
        list(&cluster["_steps"])
            .iter()
            .find(|s| s["Id"] == id)
            .map(|s| json!({ "Step": public(s) }))
            .ok_or_else(|| invalid(format!("Step id '{id}' is not valid.")))
    }

    fn end(&self, step: &mut Value, state: &str) {
        step["Status"]["State"] = json!(state);
        step["Status"]["Timeline"]["EndDateTime"] = json!(self.now());
    }

    pub(crate) fn cancel_steps(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let mut cluster = self.live(place, text(&body["ClusterId"]))?;
        let cluster_id = text(&cluster["Id"]).to_string();
        let ids = list(&body["StepIds"]);
        if ids.is_empty() {
            return Err(invalid("StepIds is required."));
        }
        let mut steps = list(&cluster["_steps"]).to_vec();
        let mut results = Vec::new();
        for id in ids {
            let found = steps.iter_mut().find(|s| s["Id"] == *id);
            let result = match found {
                Some(step) if open(step) => {
                    if state(step) == "RUNNING" {
                        let key = workload(place, &cluster_id, text(id));
                        Compute::of(&self.host).stop(&place.sb, &key);
                    }
                    self.end(step, "CANCELLED");
                    json!({"StepId": id, "Status": "SUBMITTED"})
                }
                Some(step) => json!({"StepId": id, "Status": "FAILED",
                    "Reason": format!("The step is {}.", state(step))}),
                None => json!({"StepId": id, "Status": "FAILED", "Reason": "No such step."}),
            };
            results.push(result);
        }
        cluster["_steps"] = json!(steps);
        self.save(place, &cluster)?;
        Ok(json!({ "CancelStepsInfoList": results }))
    }

    /// Cancels what has not run and stops what runs, for a cluster being terminated.
    pub(crate) fn stop_all(&self, place: &Place, cluster: &mut Value) {
        let cluster_id = text(&cluster["Id"]).to_string();
        let mut steps = list(&cluster["_steps"]).to_vec();
        for step in &mut steps {
            if state(step) == "RUNNING" {
                let key = workload(place, &cluster_id, text(&step["Id"]));
                Compute::of(&self.host).stop(&place.sb, &key);
                self.end(step, "INTERRUPTED");
            } else if state(step) == "PENDING" {
                self.end(step, "CANCELLED");
            }
        }
        cluster["_steps"] = json!(steps);
    }

    /// The cluster's state from its steps, terminating one that has nothing left to do.
    fn settle(&self, cluster: &mut Value) {
        if terminated(cluster) {
            return;
        }
        let steps = list(&cluster["_steps"]);
        let running = steps.iter().any(|s| state(s) == "RUNNING");
        if cluster["AutoTerminate"] == true && !steps.iter().any(open) {
            return self.terminate(cluster, "ALL_STEPS_COMPLETED", "Steps completed", false);
        }
        let now = if running { "RUNNING" } else { "WAITING" };
        if cluster["Status"]["State"] != now {
            cluster["Status"]["State"] = json!(now);
            cluster["_idleSince"] = json!(self.now());
        }
    }

    /// Records steps whose container is gone and clusters that have been idle for too long.
    pub(crate) fn refresh(&self, place: &Place) {
        let _guard = self.lock();
        let compute = Compute::of(&self.host);
        for mut cluster in self.all(place) {
            if terminated(&cluster) {
                continue;
            }
            let before = cluster.clone();
            let cluster_id = text(&cluster["Id"]).to_string();
            let mut steps = list(&cluster["_steps"]).to_vec();
            for step in &mut steps {
                let key = workload(place, &cluster_id, text(&step["Id"]));
                // Nothing holds it: MCLE restarted or the state was reset.
                if state(step) == "RUNNING"
                    && step["_launched"] == true
                    && compute.status(&place.sb, &key).is_none()
                {
                    self.end(step, "INTERRUPTED");
                }
            }
            let open_steps = steps.iter().any(open);
            cluster["_steps"] = json!(steps);
            let idle = cluster["_idleSince"].as_f64().unwrap_or_default();
            if let Some(limit) = cluster["_idleTimeout"].as_u64() {
                if !open_steps && self.now() - idle >= limit as f64 {
                    self.terminate(
                        &mut cluster,
                        "USER_REQUEST",
                        "Terminated after being idle",
                        false,
                    );
                }
            }
            if cluster != before {
                self.settle(&mut cluster);
                let _ = self.save(place, &cluster);
            }
        }
    }

    pub(crate) async fn advance_all(self: &Arc<Self>, place: &Place) {
        let ids: Vec<String> = {
            let _guard = self.lock();
            self.all(place)
                .iter()
                .filter(|c| !terminated(c))
                .map(|c| text(&c["Id"]).to_string())
                .collect()
        };
        for id in ids {
            self.advance(place, &id).await;
        }
    }

    /// Starts as many pending steps as the concurrency level allows.
    async fn advance(self: &Arc<Self>, place: &Place, id: &str) {
        let (cluster, chosen) = {
            let _guard = self.lock();
            let Ok(mut cluster) = self.cluster(place, id) else {
                return;
            };
            if terminated(&cluster) {
                return;
            }
            let before = cluster.clone();
            let mut chosen = Vec::new();
            if available(&self.host) {
                let level = cluster["StepConcurrencyLevel"].as_u64().unwrap_or(1) as usize;
                let mut steps = list(&cluster["_steps"]).to_vec();
                let running = steps.iter().filter(|s| state(s) == "RUNNING").count();
                let free = level.saturating_sub(running);
                for step in steps
                    .iter_mut()
                    .filter(|s| state(s) == "PENDING")
                    .take(free)
                {
                    step["Status"]["State"] = json!("RUNNING");
                    step["Status"]["StateChangeReason"] = json!({});
                    step["Status"]["Timeline"]["StartDateTime"] = json!(self.now());
                    chosen.push(step.clone());
                }
                cluster["_steps"] = json!(steps);
            }
            self.settle(&mut cluster);
            if cluster != before {
                let _ = self.save(place, &cluster);
            }
            (cluster, chosen)
        };
        for step in chosen {
            let step_id = text(&step["Id"]).to_string();
            match self.launch(place, &cluster, &step).await {
                Ok(()) => self.launched(place, id, &step_id),
                Err(why) => self.finish(place, id, &step_id, false, Some(why), None),
            }
        }
    }

    fn launched(&self, place: &Place, cluster_id: &str, step_id: &str) {
        let _guard = self.lock();
        let Ok(mut cluster) = self.cluster(place, cluster_id) else {
            return;
        };
        let mut steps = list(&cluster["_steps"]).to_vec();
        if let Some(step) = steps.iter_mut().find(|s| s["Id"] == step_id) {
            step["_launched"] = json!(true);
            // Cancelled while it was being started.
            if state(step) != "RUNNING" {
                let key = workload(place, cluster_id, step_id);
                Compute::of(&self.host).stop(&place.sb, &key);
            }
        }
        cluster["_steps"] = json!(steps);
        let _ = self.save(place, &cluster);
    }

    /// Records how a running step ended and does what its `ActionOnFailure` asks.
    fn finish(
        &self,
        place: &Place,
        cluster_id: &str,
        step_id: &str,
        ok: bool,
        reason: Option<String>,
        log_file: Option<String>,
    ) {
        let _guard = self.lock();
        let Ok(mut cluster) = self.cluster(place, cluster_id) else {
            return;
        };
        let mut steps = list(&cluster["_steps"]).to_vec();
        let Some(step) = steps
            .iter_mut()
            .find(|s| s["Id"] == step_id && state(s) == "RUNNING")
        else {
            return;
        };
        self.end(step, if ok { "COMPLETED" } else { "FAILED" });
        if let Some(file) = &log_file {
            step["LogUri"] = json!(file);
        }
        let mut action = String::new();
        if !ok {
            action = text(&step["ActionOnFailure"]).to_string();
            let message = reason.unwrap_or_else(|| "The step failed".into());
            step["Status"]["FailureDetails"] =
                json!({"Reason": "Unknown Error.", "Message": message});
            if let Some(file) = log_file {
                step["Status"]["FailureDetails"]["LogFile"] = json!(file);
            }
        }
        cluster["_steps"] = json!(steps);
        cluster["_idleSince"] = json!(self.now());
        match action.as_str() {
            "TERMINATE_CLUSTER" | "TERMINATE_JOB_FLOW" => {
                self.stop_all(place, &mut cluster);
                self.terminate(&mut cluster, "STEP_FAILURE", "A step failed", true);
            }
            "CANCEL_AND_WAIT" => {
                let mut steps = list(&cluster["_steps"]).to_vec();
                for step in steps.iter_mut().filter(|s| state(s) == "PENDING") {
                    self.end(step, "CANCELLED");
                }
                cluster["_steps"] = json!(steps);
                cluster["AutoTerminate"] = json!(false);
                self.settle(&mut cluster);
            }
            _ => self.settle(&mut cluster),
        }
        let _ = self.save(place, &cluster);
    }

    async fn launch(
        self: &Arc<Self>,
        place: &Place,
        cluster: &Value,
        step: &Value,
    ) -> Result<(), String> {
        let config = &step["Config"];
        let args: Vec<String> = list(&config["Args"])
            .iter()
            .map(|a| text(a).to_string())
            .collect();
        let runner = text(&config["Jar"]).ends_with("command-runner.jar");
        if !runner || args.first().map(String::as_str) != Some("spark-submit") {
            return Err(
                "MCLE runs only command-runner.jar steps whose first argument is \
                        spark-submit"
                    .into(),
            );
        }
        if config["Properties"]
            .as_object()
            .is_some_and(|p| !p.is_empty())
            || !config["MainClass"].is_null()
        {
            return Err("MCLE does not apply a step's Properties or MainClass".into());
        }
        check_configurations(&cluster["Configurations"]).map_err(|e| e.message)?;
        let mut submit = spark::Submit::parse(args.get(1..).unwrap_or_default())?;
        // The cluster's settings go first, so that the step's own win.
        let mut defaults: Vec<(String, String)> = list(&cluster["Configurations"])
            .iter()
            .flat_map(|c| c["Properties"].as_object().into_iter().flatten())
            .map(|(k, v)| ("--conf".into(), format!("{k}={}", text(v))))
            .collect();
        defaults.append(&mut submit.options);
        submit.options = defaults;

        let cluster_id = text(&cluster["Id"]).to_string();
        let step_id = text(&step["Id"]).to_string();
        let role = step["ExecutionRoleArn"]
            .as_str()
            .or_else(|| cluster["_jobFlowRole"].as_str())
            .unwrap_or("EMR_EC2_DefaultRole");
        let role = role_arn(&place.account, role);
        let identity = Identity::of_role(
            &place.sb,
            &role,
            "ec2",
            &cluster_id,
            text(&cluster["ClusterArn"]),
        );
        let mut fetched = HashMap::new();
        for uri in submit.remote(|u| spark::s3_uri(u).is_some()) {
            let (bucket, key) = spark::s3_uri(&uri).unwrap_or_default();
            let data = workload::get_object(&self.host, &identity, bucket, key)
                .await
                .map_err(|e| format!("cannot read {uri}: {}", e.message))?;
            fetched.insert(uri, data.to_vec());
        }
        let env = workload::environment(&self.host, &identity, Some(&role));
        let app = spark::application(&submit, &fetched, env, MEMORY_MB)?;
        let log = spark::s3_uri(text(&cluster["LogUri"]).trim_end_matches('/'))
            .map(|(b, p)| (b.to_string(), format!("{p}/")))
            .or_else(|| {
                // A bucket with no prefix.
                let bucket = text(&cluster["LogUri"])
                    .split_once("://")?
                    .1
                    .trim_end_matches('/');
                (!bucket.is_empty()).then(|| (bucket.to_string(), String::new()))
            })
            .map(|(b, p)| (b, format!("{p}{cluster_id}/steps/{step_id}/stderr")));
        let key = workload(place, &cluster_id, &step_id);
        let spec = WorkloadSpec {
            containers: vec![app.container],
            replicas: 1,
            restart: Restart::Never,
            observer: Some(Arc::new(Watch {
                emr: Arc::downgrade(self),
                place: place.clone(),
                cluster: cluster_id,
                step: step_id,
                identity,
                log,
                output: Mutex::default(),
                _files: app.staged,
            })),
            ..Default::default()
        };
        Compute::of(&self.host)
            .run_job(&place.sb, &key, spec)
            .await
            .map(|_| ())
            .map_err(|e| e.message)
    }
}

/// Keeps what a step writes, and records how it ended.
struct Watch {
    emr: Weak<Emr>,
    place: Place,
    cluster: String,
    step: String,
    identity: Identity,
    /// Bucket and key of the step's log.
    log: Option<(String, String)>,
    output: Mutex<String>,
    _files: mcle_engine_compute::staged::Staged,
}

#[async_trait::async_trait]
impl Observer for Watch {
    async fn log(&self, _instance: &str, _container: &str, lines: Vec<String>) {
        let mut output = self.output.lock().unwrap_or_else(|p| p.into_inner());
        for line in lines {
            if output.len() + line.len() >= MAX_LOG {
                break;
            }
            output.push_str(&line);
            output.push('\n');
        }
    }

    async fn stopped(&self, status: &InstanceStatus) {
        let Some(emr) = self.emr.upgrade() else {
            return;
        };
        let output = self
            .output
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let mut log_file = None;
        if let Some((bucket, key)) = &self.log {
            let content = output.clone().into_bytes().into();
            match workload::put_object(&emr.host, &self.identity, bucket, key, content).await {
                Ok(()) => log_file = Some(format!("s3://{bucket}/{key}")),
                Err(e) => tracing::warn!("emr: the step log was not written: {}", e.message),
            }
        }
        let reason = match (spark::hint(&output), &status.reason) {
            (Some(hint), Some(reason)) => Some(format!("{hint} {reason}")),
            (_, reason) => reason.clone(),
        };
        emr.finish(
            &self.place,
            &self.cluster,
            &self.step,
            status.succeeded(),
            reason,
            log_file,
        );
        let key = workload(&self.place, &self.cluster, &self.step);
        Compute::of(&emr.host).delete(&self.place.sb, &key).await;
        emr.advance_all(&self.place).await;
    }
}
