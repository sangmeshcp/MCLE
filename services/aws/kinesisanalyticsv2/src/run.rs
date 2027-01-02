//! Running a Flink application: one JobManager in application mode and one TaskManager of the
//! Apache Flink image, sharing a network.

use crate::config::code_location;
use crate::{in_use, invalid, list, not_now, text, Flink, Place};
use mcle_cloud_aws::workload::{self, Identity};
use mcle_engine_compute::{
    app, staged::Staged, Compute, ComputeEngine, InstanceStatus, Observer, Restart, WorkloadSpec,
};
use mcle_sdk::traits::ImageRef;
use mcle_sdk::CloudError;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};

const CONFIG: &str = "ApplicationConfigurationDescription";
const RUNTIMES: [(&str, &str); 2] = [
    ("FLINK-1_20", "flink:1.20-java17"),
    ("FLINK-2_2", "flink:2.2.2-java17"),
];
/// Where the runtime library of Managed Service for Apache Flink reads the property groups.
const PROPERTIES_DIR: &str = "/etc/flink";
const USRLIB: &str = "/opt/flink/usrlib";

pub(crate) fn run_configuration(given: &Value) -> Result<Value, CloudError> {
    let restore = &given["ApplicationRestoreConfiguration"];
    if restore["ApplicationRestoreType"] == "RESTORE_FROM_CUSTOM_SNAPSHOT" {
        return Err(invalid("MCLE takes no savepoints to restore from."));
    }
    let mut out = json!({});
    if !given["FlinkRunConfiguration"].is_null() {
        out["FlinkRunConfigurationDescription"] = given["FlinkRunConfiguration"].clone();
    }
    if !restore.is_null() {
        out["ApplicationRestoreConfigurationDescription"] = restore.clone();
    }
    Ok(out)
}

/// The JobManager's settings as `-D` options.
fn options(detail: &Value) -> Vec<String> {
    let flink = &detail[CONFIG]["FlinkApplicationConfigurationDescription"];
    let parallelism = &flink["ParallelismConfigurationDescription"]["Parallelism"];
    let checkpoints = &flink["CheckpointConfigurationDescription"];
    let mut out = vec![format!(
        "-Dparallelism.default={}",
        parallelism.as_u64().unwrap_or(1)
    )];
    if checkpoints["CheckpointingEnabled"] == true {
        for (option, member) in [
            ("interval", "CheckpointInterval"),
            ("min-pause", "MinPauseBetweenCheckpoints"),
        ] {
            if let Some(ms) = checkpoints[member].as_u64() {
                out.push(format!("-Dexecution.checkpointing.{option}={ms}ms"));
            }
        }
    }
    out
}

/// The log group and stream of the application's CloudWatch logging option.
fn log_target(detail: &Value) -> Option<(String, String)> {
    let arn =
        list(&detail["CloudWatchLoggingOptionDescriptions"]).first()?["LogStreamARN"].as_str()?;
    let (_, rest) = arn.split_once(":log-group:")?;
    let (group, stream) = rest.split_once(":log-stream:")?;
    Some((group.into(), stream.into()))
}

impl Flink {
    /// Brings running applications in line with their containers.
    pub(crate) fn refresh(&self, place: &Place) {
        let _guard = self.lock();
        let compute = Compute::of(&self.host);
        for (_, mut app) in self.apps.list(&place.sb, &place.key("")) {
            let status = text(&app["detail"]["ApplicationStatus"]).to_string();
            if !["STARTING", "RUNNING"].contains(&status.as_str()) {
                continue;
            }
            let next = match compute.status(&place.sb, text(&app["workload"])) {
                // Nothing holds it: MCLE restarted or the state was reset.
                None if app["launched"] == true => "READY",
                Some(s) if status == "STARTING" && s.running > 0 => "RUNNING",
                _ => continue,
            };
            app["detail"]["ApplicationStatus"] = json!(next);
            let _ = self.save(place, &app);
        }
    }

    pub(crate) fn stop_containers(&self, place: &Place, name: &str) {
        if let Ok(app) = self.app(place, name) {
            if let Some(key) = app["workload"].as_str() {
                Compute::of(&self.host).stop(&place.sb, key);
            }
        }
    }

    pub(crate) async fn start(
        self: &Arc<Self>,
        place: &Place,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let name = text(&body["ApplicationName"]);
        if !Compute::of(&self.host).available() {
            self.app(place, name)?;
            return Err(not_now(
                "MCLE runs no application without --sidecars <docker|podman>.",
            ));
        }
        let operation = {
            let _guard = self.lock();
            let mut app = self.app(place, name)?;
            if app["detail"]["ApplicationStatus"] != "READY" {
                return Err(in_use(format!(
                    "The application is {}.",
                    text(&app["detail"]["ApplicationStatus"])
                )));
            }
            if !body["RunConfiguration"].is_null() {
                app["detail"][CONFIG]["RunConfigurationDescription"] =
                    run_configuration(&body["RunConfiguration"])?;
            }
            runnable(&app["detail"])?;
            app["detail"]["ApplicationStatus"] = json!("STARTING");
            app["detail"]["LastUpdateTimestamp"] = json!(self.now());
            app["workload"] = json!(format!(
                "flink/{}/{}/{name}/{}",
                place.account,
                place.region,
                self.host.ids.alnum(12)
            ));
            app["launched"] = json!(false);
            let operation = self.operation(&mut app, "StartApplication");
            self.save(place, &app)?;
            operation
        };
        if let Err(why) = self.launch(place, name).await {
            let _guard = self.lock();
            let mut app = self.app(place, name)?;
            app["detail"]["ApplicationStatus"] = json!("READY");
            self.save(place, &app)?;
            return Err(
                CloudError::invalid(why).with_code("InvalidApplicationConfigurationException")
            );
        }
        Ok(json!({ "OperationId": operation }))
    }

    async fn launch(self: &Arc<Self>, place: &Place, name: &str) -> Result<(), String> {
        let app_record = self.app(place, name).map_err(|e| e.message)?;
        let detail = &app_record["detail"];
        let key = text(&app_record["workload"]).to_string();
        let role = text(&detail["ServiceExecutionRole"]);
        let identity =
            Identity::of_role(&place.sb, role, "kinesisanalytics", name, &place.arn(name));
        let (bucket, object, _) =
            code_location(detail).ok_or("the application's code must be a jar in S3")?;
        let jar = workload::get_object(&self.host, &identity, &bucket, &object)
            .await
            .map_err(|e| format!("cannot read the code: {}", e.message))?;
        if !jar.starts_with(b"PK") {
            return Err("the application's code is not a jar".into());
        }
        let groups =
            &detail[CONFIG]["EnvironmentPropertyDescriptions"]["PropertyGroupDescriptions"];
        let properties = json!(list(groups));
        let staged = Staged::new()?;
        staged.write("usrlib", "application.jar", &jar)?;
        staged.write(
            "properties",
            "application_properties.json",
            properties.to_string().as_bytes(),
        )?;
        let runtime = text(&detail["RuntimeEnvironment"]);
        let image = std::env::var("MCLE_FLINK_IMAGE")
            .ok()
            .filter(|i| !i.is_empty())
            .or_else(|| {
                RUNTIMES
                    .iter()
                    .find(|(r, _)| *r == runtime)
                    .map(|(_, i)| i.to_string())
            })
            .ok_or("no image for the runtime")?;
        let mut env: BTreeMap<String, String> =
            workload::environment(&self.host, &identity, Some(role));
        env.insert("JOB_MANAGER_RPC_ADDRESS".into(), "localhost".into());
        let slots = detail[CONFIG]["FlinkApplicationConfigurationDescription"]
            ["ParallelismConfigurationDescription"]["Parallelism"]
            .as_u64()
            .unwrap_or(1);
        env.insert(
            "TASK_MANAGER_NUMBER_OF_TASK_SLOTS".into(),
            slots.to_string(),
        );
        let container = |part: &str, command: Vec<String>| {
            app::container(
                part,
                ImageRef {
                    reference: image.clone(),
                    auth: None,
                },
                Vec::new(),
                command,
                env.clone(),
                app::limits(2 << 30, 0.0),
            )
        };
        let mut command = vec!["standalone-job".to_string()];
        command.extend(options(detail));
        let restore = &detail[CONFIG]["RunConfigurationDescription"];
        if restore["FlinkRunConfigurationDescription"]["AllowNonRestoredState"] == true {
            command.push("--allowNonRestoredState".into());
        }
        let mut jobmanager = container("jobmanager", command);
        let mut taskmanager = container("taskmanager", vec!["taskmanager".into()]);
        for c in [&mut jobmanager, &mut taskmanager] {
            c.mounts = vec![
                staged.mount("usrlib", USRLIB, true)?,
                staged.mount("properties", PROPERTIES_DIR, true)?,
            ];
        }
        let spec = WorkloadSpec {
            containers: vec![jobmanager, taskmanager],
            replicas: 1,
            restart: Restart::Never,
            observer: Some(Arc::new(Watch {
                service: Arc::downgrade(self),
                place: place.clone(),
                name: name.to_string(),
                key: key.clone(),
                identity,
                log: log_target(detail),
                created: Mutex::new(false),
                _files: staged,
            })),
            ..Default::default()
        };
        Compute::of(&self.host)
            .run_job(&place.sb, &key, spec)
            .await
            .map_err(|e| e.message)?;
        let _guard = self.lock();
        let mut app = self.app(place, name).map_err(|e| e.message)?;
        if app["workload"] == key.as_str() {
            app["launched"] = json!(true);
            self.save(place, &app).map_err(|e| e.message)?;
        }
        Ok(())
    }

    pub(crate) fn stop(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let mut app = self.app(place, text(&body["ApplicationName"]))?;
        let status = text(&app["detail"]["ApplicationStatus"]);
        if status != "RUNNING" && !(body["Force"] == true && status == "STARTING") {
            return Err(in_use(format!("The application is {status}.")));
        }
        Compute::of(&self.host).stop(&place.sb, text(&app["workload"]));
        app["detail"]["ApplicationStatus"] = json!("READY");
        app["detail"]["LastUpdateTimestamp"] = json!(self.now());
        let operation = self.operation(&mut app, "StopApplication");
        self.save(place, &app)?;
        Ok(json!({ "OperationId": operation }))
    }

    /// Replaces the containers of a running application with ones of its current configuration.
    pub(crate) async fn restart(self: &Arc<Self>, place: &Place, name: &str) {
        let key = {
            let _guard = self.lock();
            let Ok(mut app) = self.app(place, name) else {
                return;
            };
            Compute::of(&self.host).stop(&place.sb, text(&app["workload"]));
            let key = format!(
                "flink/{}/{}/{name}/{}",
                place.account,
                place.region,
                self.host.ids.alnum(12)
            );
            app["workload"] = json!(key);
            app["launched"] = json!(false);
            app["detail"]["ApplicationStatus"] = json!("STARTING");
            let _ = self.save(place, &app);
            key
        };
        let started = match self.app(place, name) {
            Ok(app) => runnable(&app["detail"]).map_err(|e| e.message),
            Err(e) => Err(e.message),
        };
        let started = match started {
            Ok(()) => self.launch(place, name).await,
            e => e,
        };
        if started.is_err() {
            self.ended(place, name, &key);
        }
    }

    pub(crate) async fn rollback(
        self: &Arc<Self>,
        place: &Place,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let name = text(&body["ApplicationName"]);
        let operation;
        {
            let _guard = self.lock();
            let mut app = self.current(place, body)?;
            if app["detail"]["ApplicationStatus"] != "RUNNING" {
                return Err(not_now("Only a running application can be rolled back."));
            }
            let previous = app["detail"].clone();
            let mut restored = list(&app["versions"])
                .last()
                .cloned()
                .ok_or_else(|| not_now("There is no earlier version."))?;
            restored["ApplicationStatus"] = previous["ApplicationStatus"].clone();
            restored["ApplicationVersionId"] = previous["ApplicationVersionId"].clone();
            app["detail"] = restored;
            let from = previous["ApplicationVersionId"].clone();
            self.bump(&mut app, previous);
            app["detail"]["ApplicationVersionRolledBackFrom"] = from;
            operation = self.operation(&mut app, "RollbackApplication");
            self.save(place, &app)?;
        }
        self.restart(place, name).await;
        let app = self.app(place, name)?;
        Ok(json!({"ApplicationDetail": app["detail"], "OperationId": operation}))
    }

    /// The application's job ended or never started: it is ready again.
    fn ended(&self, place: &Place, name: &str, key: &str) {
        let _guard = self.lock();
        let Ok(mut app) = self.app(place, name) else {
            return;
        };
        if app["workload"] == key {
            app["detail"]["ApplicationStatus"] = json!("READY");
            app["detail"]["LastUpdateTimestamp"] = json!(self.now());
            let _ = self.save(place, &app);
        }
    }
}

/// Whether MCLE can run the application as it is configured.
fn runnable(detail: &Value) -> Result<(), CloudError> {
    let refuse = |why: &str| {
        Err(CloudError::invalid(why).with_code("InvalidApplicationConfigurationException"))
    };
    let runtime = text(&detail["RuntimeEnvironment"]);
    if !RUNTIMES.iter().any(|(r, _)| *r == runtime) {
        return refuse("MCLE runs FLINK-1_20 and FLINK-2_2 applications only.");
    }
    let code = &detail[CONFIG]["ApplicationCodeConfigurationDescription"];
    if code["CodeContentType"] != "ZIPFILE" || code_location(detail).is_none() {
        return refuse("MCLE runs an application whose code is a jar in S3.");
    }
    Ok(())
}

/// Sends what the containers write to CloudWatch Logs and records that they ended.
struct Watch {
    service: Weak<Flink>,
    place: Place,
    name: String,
    key: String,
    identity: Identity,
    log: Option<(String, String)>,
    created: Mutex<bool>,
    _files: Staged,
}

#[async_trait::async_trait]
impl Observer for Watch {
    async fn log(&self, _instance: &str, _container: &str, lines: Vec<String>) {
        let (Some(service), Some((group, stream))) = (self.service.upgrade(), &self.log) else {
            return;
        };
        let create = !std::mem::replace(
            &mut *self.created.lock().unwrap_or_else(|p| p.into_inner()),
            true,
        );
        workload::write_log(&service.host, &self.identity, group, stream, create, lines).await;
    }

    async fn stopped(&self, _status: &InstanceStatus) {
        let Some(service) = self.service.upgrade() else {
            return;
        };
        service.ended(&self.place, &self.name, &self.key);
        Compute::of(&service.host)
            .delete(&self.place.sb, &self.key)
            .await;
    }
}
