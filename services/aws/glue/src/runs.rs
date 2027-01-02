//! Job runs. With `--sidecars` a plain Spark or Python script of a job, read from S3, runs in a
//! container of the Apache Spark image. AWS Glue's own library is not there.

use crate::{invalid, location, missing, text, JOB};
use mcle_cloud_aws::workload::{self, Identity};
use mcle_engine_compute::{
    app, spark, staged::Staged, Compute, ComputeEngine, InstanceStatus, Observer, Restart,
    WorkloadSpec,
};
use mcle_sdk::traits::ImageRef;
use mcle_sdk::{CloudError, Host, RequestContext, SandboxId, Store};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

const RUN: &str = "jobrun";
const PAGE: usize = 200;
const FILES: &str = "/opt/mcle/files";
const NO_AWSGLUE: &str = "The script imports awsglue. AWS Glue's Python library is not available \
                          in MCLE; only plain Spark and Python run.";
/// Job arguments that would change how a script runs and that MCLE cannot honour.
const REFUSED: [&str; 6] = [
    "--additional-python-modules",
    "--python-modules-installer-option",
    "--datalake-formats",
    "--enable-glue-datacatalog",
    "--user-jars-first",
    "--scriptLocation",
];

#[derive(Clone)]
struct Place {
    sb: SandboxId,
    account: String,
    region: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Place {
        let (account, region) = location(ctx);
        Place {
            sb: ctx.sandbox.clone(),
            account,
            region,
        }
    }

    fn key(&self, kind: &str, id: &str) -> String {
        format!("{}/{}/{kind}/{id}", self.account, self.region)
    }

    fn run_key(&self, job: &str, id: &str) -> String {
        self.key(RUN, &format!("{job}/{id}"))
    }

    fn workload(&self, job: &str, id: &str) -> String {
        format!("glue/{}/{}/{job}/{id}", self.account, self.region)
    }
}

pub(crate) struct Runs {
    pub host: Host,
    /// The store the job definitions are in.
    pub records: Store<Value>,
    lock: Mutex<()>,
}

fn active(run: &Value) -> bool {
    matches!(text(run, "JobRunState"), "STARTING" | "RUNNING")
}

fn public(run: &Value) -> Value {
    let mut out = run.clone();
    if let Some(o) = out.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    out
}

/// The job's arguments with the run's over them, and what the job does not let a run override.
fn arguments(job: &Value, given: &Value) -> Result<BTreeMap<String, String>, CloudError> {
    let mut out = BTreeMap::new();
    for source in [
        &job["DefaultArguments"],
        given,
        &job["NonOverridableArguments"],
    ] {
        for (k, v) in source.as_object().into_iter().flatten() {
            let v = v
                .as_str()
                .ok_or_else(|| invalid(format!("The argument {k} must be a string.")))?;
            out.insert(k.clone(), v.to_string());
        }
    }
    if let Some(k) = REFUSED.iter().find(|k| out.contains_key(**k)) {
        return Err(invalid(format!("MCLE cannot apply the job argument {k}.")));
    }
    Ok(out)
}

fn files(arguments: &BTreeMap<String, String>, name: &str) -> Vec<String> {
    arguments
        .get(name)
        .into_iter()
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .collect()
}

fn imports_awsglue(script: &[u8]) -> bool {
    String::from_utf8_lossy(script).lines().any(|l| {
        let l = l.trim_start();
        l.starts_with("from awsglue") || l.starts_with("import awsglue")
    })
}

/// What one run is started from.
struct Launch {
    command: String,
    script: String,
    arguments: BTreeMap<String, String>,
    role: String,
}

impl Runs {
    pub fn new(host: &Host, records: Store<Value>) -> Arc<Runs> {
        Arc::new(Runs {
            host: host.clone(),
            records,
            lock: Mutex::new(()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn now(&self) -> f64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as f64 / 1000.0
    }

    fn job(&self, place: &Place, name: &str) -> Result<Value, CloudError> {
        self.records
            .get(&place.sb, &place.key(JOB, name))
            .ok_or_else(|| missing(&format!("Job {name}")))
    }

    fn run(&self, place: &Place, job: &str, id: &str) -> Option<Value> {
        self.records.get(&place.sb, &place.run_key(job, id))
    }

    fn save(&self, place: &Place, run: &mut Value) -> Result<(), CloudError> {
        run["LastModifiedOn"] = json!(self.now());
        let key = place.run_key(text(run, "JobName"), text(run, "Id"));
        self.records.put(&place.sb, &key, run)?;
        Ok(())
    }

    fn runs(&self, place: &Place, job: &str) -> Vec<Value> {
        self.records
            .list(&place.sb, &place.key(RUN, &format!("{job}/")))
            .into_iter()
            .map(|(_, r)| r)
            .collect()
    }

    fn end(&self, run: &mut Value, state: &str, message: Option<String>) {
        let now = self.now();
        run["JobRunState"] = json!(state);
        run["CompletedOn"] = json!(now);
        let started = run["StartedOn"].as_f64().unwrap_or(now);
        run["ExecutionTime"] = json!((now - started).max(0.0) as u64);
        if let Some(m) = message {
            run["ErrorMessage"] = json!(m);
        }
    }

    /// Records runs whose container is gone and stops those over their timeout.
    fn refresh(&self, place: &Place, job: &str) {
        let _guard = self.lock();
        let compute = Compute::of(&self.host);
        for mut run in self.runs(place, job) {
            if !active(&run) {
                continue;
            }
            let key = place.workload(job, text(&run, "Id"));
            let Some(status) = compute.status(&place.sb, &key) else {
                // Nothing holds it: MCLE restarted or the state was reset.
                if run["_launched"] == true {
                    self.end(&mut run, "ERROR", Some("The run was lost.".into()));
                    let _ = self.save(place, &mut run);
                }
                continue;
            };
            let minutes = run["Timeout"].as_u64().unwrap_or(2880);
            let started = run["StartedOn"].as_f64().unwrap_or_default();
            if self.now() - started >= (minutes * 60) as f64 {
                compute.stop(&place.sb, &key);
                self.end(&mut run, "TIMEOUT", Some("The run timed out.".into()));
                let _ = self.save(place, &mut run);
            } else if run["JobRunState"] == "STARTING" && status.running > 0 {
                run["JobRunState"] = json!("RUNNING");
                let _ = self.save(place, &mut run);
            }
        }
    }

    pub async fn start(
        self: &Arc<Self>,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let place = Place::of(ctx);
        let name = text(body, "JobName").to_string();
        let job = self.job(&place, &name)?;
        if !Compute::of(&self.host).available() {
            let mut e = CloudError::not_implemented("glue", "StartJobRun");
            e.message = "MCLE runs no job without --sidecars <docker|podman>; with it, plain \
                         Spark and Python shell jobs run."
                .into();
            return Err(e);
        }
        if body["JobRunQueuingEnabled"] == true || job["JobRunQueuingEnabled"] == true {
            return Err(invalid("MCLE does not queue job runs."));
        }
        if !body["ExecutionRoleSessionPolicy"].is_null() {
            return Err(invalid("MCLE does not apply ExecutionRoleSessionPolicy."));
        }
        let args = arguments(&job, &body["Arguments"])?;
        let command = text(&job["Command"], "Name").to_string();
        if !["glueetl", "pythonshell"].contains(&command.as_str()) {
            return Err(invalid(format!(
                "MCLE runs glueetl and pythonshell jobs, not {command}."
            )));
        }
        let script = text(&job["Command"], "ScriptLocation").to_string();
        if spark::s3_uri(&script).is_none() {
            return Err(invalid("Command.ScriptLocation must be an s3:// path."));
        }
        let role = text(&job, "Role");
        let role = match role.starts_with("arn:") {
            true => role.to_string(),
            false => format!("arn:aws:iam::{}:role/{role}", place.account),
        };
        let launch = Launch {
            command,
            script,
            arguments: args,
            role,
        };
        let id = {
            let _guard = self.lock();
            let limit = job["ExecutionProperty"]["MaxConcurrentRuns"]
                .as_u64()
                .unwrap_or(1);
            let running = self
                .runs(&place, &name)
                .iter()
                .filter(|r| active(r))
                .count();
            if running as u64 >= limit {
                return Err(
                    CloudError::invalid(format!("Concurrent runs exceeded for {name}"))
                        .with_code("ConcurrentRunsExceededException"),
                );
            }
            let id = format!("jr_{}", self.host.ids.hex(64));
            let now = self.now();
            let given = body["Arguments"].as_object();
            let mut run = json!({
                "Id": id, "Attempt": 0, "JobName": name, "StartedOn": now,
                "JobRunState": "STARTING", "ExecutionTime": 0,
                "Arguments": given.cloned().unwrap_or_else(Map::new),
                "LogGroupName": log_group(&launch.command),
                "PredecessorRuns": [],
                "Timeout": body["Timeout"].as_u64().or(job["Timeout"].as_u64()).unwrap_or(2880),
            });
            for key in [
                "AllocatedCapacity",
                "MaxCapacity",
                "WorkerType",
                "NumberOfWorkers",
                "SecurityConfiguration",
                "NotificationProperty",
                "ExecutionClass",
                "GlueVersion",
            ] {
                let value = match body[key].is_null() {
                    true => &job[key],
                    false => &body[key],
                };
                if !value.is_null() {
                    run[key] = value.clone();
                }
            }
            self.save(&place, &mut run)?;
            id
        };
        self.launch(&place, &name, &id, Arc::new(launch)).await;
        Ok(json!({ "JobRunId": id }))
    }

    /// Starts the container of a recorded run; a failure ends the run.
    async fn launch(self: &Arc<Self>, place: &Place, job: &str, id: &str, launch: Arc<Launch>) {
        let started = self.container(place, job, id, launch).await;
        let _guard = self.lock();
        let Some(mut run) = self.run(place, job, id) else {
            return;
        };
        match started {
            Ok(()) => {
                run["_launched"] = json!(true);
                // Stopped while it was being started.
                if !active(&run) {
                    Compute::of(&self.host).stop(&place.sb, &place.workload(job, id));
                }
            }
            Err(why) if active(&run) => self.end(&mut run, "FAILED", Some(why)),
            Err(_) => {}
        }
        let _ = self.save(place, &mut run);
    }

    async fn container(
        self: &Arc<Self>,
        place: &Place,
        job: &str,
        id: &str,
        launch: Arc<Launch>,
    ) -> Result<(), String> {
        let arn = format!("arn:aws:glue:{}:{}:job/{job}", place.region, place.account);
        let identity = Identity::of_role(&place.sb, &launch.role, "glue", id, &arn);
        let args = &launch.arguments;
        let py_files = files(args, "--extra-py-files");
        let jars = files(args, "--extra-jars");
        let extra = files(args, "--extra-files");
        let mut wanted = vec![launch.script.clone()];
        wanted.extend(py_files.iter().chain(&jars).chain(&extra).cloned());
        let mut fetched = HashMap::new();
        for uri in wanted {
            let (bucket, key) =
                spark::s3_uri(&uri).ok_or_else(|| format!("{uri} is not an s3:// path"))?;
            let data = workload::get_object(&self.host, &identity, bucket, key)
                .await
                .map_err(|e| format!("cannot read {uri}: {}", e.message))?;
            fetched.insert(uri, data.to_vec());
        }
        if fetched
            .get(&launch.script)
            .is_some_and(|s| imports_awsglue(s))
        {
            return Err(NO_AWSGLUE.into());
        }
        // Glue hands a script every argument, and its own names beside them.
        let mut passed: Vec<String> = args
            .iter()
            .filter(|(k, _)| k.as_str() != "--conf")
            .flat_map(|(k, v)| [k.clone(), v.clone()])
            .collect();
        for (k, v) in [("--JOB_NAME", job), ("--JOB_RUN_ID", id)] {
            passed.extend([k.to_string(), v.to_string()]);
        }
        let env = workload::environment(&self.host, &identity, Some(&launch.role));
        let (container, staged) = if launch.command == "glueetl" {
            if !launch.script.ends_with(".py") && !launch.script.ends_with(".jar") {
                return Err("MCLE runs Python scripts and jars, not Scala source".into());
            }
            let mut options = Vec::new();
            if let Some(class) = args.get("--class") {
                options.push(("--class".to_string(), class.clone()));
            }
            // Glue writes more than one setting as `a=b --conf c=d`.
            for conf in args
                .get("--conf")
                .into_iter()
                .flat_map(|c| c.split("--conf"))
            {
                options.push(("--conf".to_string(), conf.trim().to_string()));
            }
            let submit = spark::Submit {
                options,
                jars,
                py_files,
                files: extra,
                application: launch.script.clone(),
                args: passed,
                ..Default::default()
            };
            let app = spark::application(&submit, &fetched, env, 2048)?;
            (app.container, app.staged)
        } else {
            python(&launch.script, &py_files, &extra, &fetched, passed, env)?
        };
        let spec = WorkloadSpec {
            containers: vec![container],
            replicas: 1,
            restart: Restart::Never,
            observer: Some(Arc::new(Watch {
                runs: Arc::downgrade(self),
                place: place.clone(),
                job: job.to_string(),
                id: id.to_string(),
                group: format!("{}/output", log_group(&launch.command)),
                identity,
                launch,
                seen: Mutex::default(),
                _files: staged,
            })),
            ..Default::default()
        };
        Compute::of(&self.host)
            .run_job(&place.sb, &place.workload(job, id), spec)
            .await
            .map(|_| ())
            .map_err(|e| e.message)
    }

    pub fn get(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let place = Place::of(ctx);
        let name = text(body, "JobName").to_string();
        self.job(&place, &name)?;
        self.refresh(&place, &name);
        let id = text(body, "RunId");
        self.run(&place, &name, id)
            .map(|r| json!({ "JobRun": public(&r) }))
            .ok_or_else(|| missing(&format!("Job run {id}")))
    }

    pub fn list(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let place = Place::of(ctx);
        let name = text(body, "JobName").to_string();
        self.job(&place, &name)?;
        self.refresh(&place, &name);
        let mut runs = self.runs(&place, &name);
        runs.sort_by(|a, b| {
            let at = |r: &Value| r["StartedOn"].as_f64().unwrap_or_default();
            at(b).total_cmp(&at(a))
        });
        let start = match body["NextToken"].as_str() {
            None | Some("") => 0,
            Some(t) => t
                .parse::<usize>()
                .map_err(|_| invalid("NextToken is not valid."))?,
        };
        let size = body["MaxResults"]
            .as_u64()
            .map_or(PAGE, |n| (n as usize).clamp(1, PAGE));
        let end = runs.len().min(start.saturating_add(size));
        let page: Vec<Value> = runs
            .get(start..end)
            .unwrap_or_default()
            .iter()
            .map(public)
            .collect();
        let mut out = json!({ "JobRuns": page });
        if end < runs.len() {
            out["NextToken"] = json!(end.to_string());
        }
        Ok(out)
    }

    pub fn stop(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let place = Place::of(ctx);
        let name = text(body, "JobName").to_string();
        let ids = body["JobRunIds"]
            .as_array()
            .filter(|ids| (1..=25).contains(&ids.len()))
            .ok_or_else(|| invalid("JobRunIds takes 1 to 25 ids."))?;
        let _guard = self.lock();
        let (mut done, mut errors) = (Vec::new(), Vec::new());
        for id in ids.iter().filter_map(Value::as_str) {
            let mut run = self.run(&place, &name, id);
            match &mut run {
                Some(run) if active(run) => {
                    Compute::of(&self.host).stop(&place.sb, &place.workload(&name, id));
                    self.end(run, "STOPPED", None);
                    self.save(&place, run)?;
                    done.push(json!({"JobName": name, "JobRunId": id}));
                }
                found => {
                    let (code, message) = match found {
                        Some(r) => (
                            "InvalidInputException",
                            format!("The run is {}.", text(r, "JobRunState")),
                        ),
                        None => ("EntityNotFoundException", "Job run not found.".to_string()),
                    };
                    errors.push(json!({"JobName": name, "JobRunId": id,
                        "ErrorDetail": {"ErrorCode": code, "ErrorMessage": message}}));
                }
            }
        }
        Ok(json!({"SuccessfulSubmissions": done, "Errors": errors}))
    }

    /// Records how a run's container ended; returns the id of the retry to start, if any.
    fn ended(&self, watch: &Watch, status: &InstanceStatus) -> Option<String> {
        let _guard = self.lock();
        let place = &watch.place;
        let mut run = self.run(place, &watch.job, &watch.id)?;
        if !active(&run) {
            return None;
        }
        if status.succeeded() {
            self.end(&mut run, "SUCCEEDED", None);
            let _ = self.save(place, &mut run);
            return None;
        }
        let seen = watch.seen.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let reason = status.reason.clone().unwrap_or_default();
        let message = match seen.hint {
            Some(hint) => format!("{hint} {reason}"),
            None => reason,
        };
        self.end(&mut run, "FAILED", Some(message));
        let _ = self.save(place, &mut run);
        let job = self.job(place, &watch.job).ok()?;
        let attempt = run["Attempt"].as_u64().unwrap_or(0);
        if attempt >= job["MaxRetries"].as_u64().unwrap_or(0) {
            return None;
        }
        let first = watch.id.split("_attempt_").next().unwrap_or_default();
        let id = format!("{first}_attempt_{}", attempt + 1);
        let mut retry = run.clone();
        if let Some(o) = retry.as_object_mut() {
            for k in ["CompletedOn", "ErrorMessage", "_launched"] {
                o.remove(k);
            }
        }
        retry["Id"] = json!(id);
        retry["PreviousRunId"] = json!(watch.id);
        retry["Attempt"] = json!(attempt + 1);
        retry["StartedOn"] = json!(self.now());
        retry["ExecutionTime"] = json!(0);
        retry["JobRunState"] = json!("STARTING");
        self.save(place, &mut retry).ok()?;
        Some(id)
    }
}

fn log_group(command: &str) -> &'static str {
    match command {
        "pythonshell" => "/aws-glue/python-jobs",
        _ => "/aws-glue/jobs",
    }
}

/// A Python shell script run by the image's `python3`.
fn python(
    script: &str,
    py_files: &[String],
    extra: &[String],
    fetched: &HashMap<String, Vec<u8>>,
    args: Vec<String>,
    mut env: BTreeMap<String, String>,
) -> Result<(mcle_engine_compute::ContainerDef, Staged), String> {
    let staged = Staged::new()?;
    let place = |uri: &str| {
        let name = uri
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty() && !n.starts_with('.'))
            .ok_or_else(|| format!("{uri} does not end in a file name"))?;
        let content = fetched.get(uri).map(Vec::as_slice).unwrap_or_default();
        staged.write("files", name, content)?;
        Ok::<_, String>(format!("{FILES}/{name}"))
    };
    let main = place(script)?;
    let mut path = vec![FILES.to_string()];
    for uri in py_files {
        let at = place(uri)?;
        if !at.ends_with(".py") {
            path.push(at);
        }
    }
    for uri in extra {
        place(uri)?;
    }
    env.insert("PYTHONPATH".into(), path.join(":"));
    env.insert("PYTHONUNBUFFERED".into(), "1".into());
    let mut command = vec![main];
    command.extend(args);
    let image = ImageRef {
        reference: spark::image(),
        auth: None,
    };
    let mut container = app::container(
        "python",
        image,
        vec!["python3".into()],
        command,
        env,
        app::limits(1 << 30, 0.0),
    );
    container.mounts = vec![staged.mount("files", FILES, true)?];
    Ok((container, staged))
}

#[derive(Clone, Default)]
struct Seen {
    any: bool,
    hint: Option<&'static str>,
}

/// Sends what a run writes to CloudWatch Logs, and records how it ended.
struct Watch {
    runs: Weak<Runs>,
    place: Place,
    job: String,
    id: String,
    group: String,
    identity: Identity,
    launch: Arc<Launch>,
    seen: Mutex<Seen>,
    _files: Staged,
}

#[async_trait::async_trait]
impl Observer for Watch {
    async fn log(&self, _instance: &str, _container: &str, lines: Vec<String>) {
        let Some(runs) = self.runs.upgrade() else {
            return;
        };
        let create = {
            let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
            if seen.hint.is_none() {
                seen.hint = lines.iter().find_map(|l| spark::hint(l));
            }
            !std::mem::replace(&mut seen.any, true)
        };
        workload::write_log(
            &runs.host,
            &self.identity,
            &self.group,
            &self.id,
            create,
            lines,
        )
        .await;
    }

    async fn stopped(&self, status: &InstanceStatus) {
        let Some(runs) = self.runs.upgrade() else {
            return;
        };
        let retry = runs.ended(self, status);
        Compute::of(&runs.host)
            .delete(&self.place.sb, &self.place.workload(&self.job, &self.id))
            .await;
        if let Some(id) = retry {
            Box::pin(runs.launch(&self.place, &self.job, &id, self.launch.clone())).await;
        }
    }
}
