//! Running an environment: `airflow standalone` of the Apache Airflow image, with the DAGs of the
//! environment's bucket copied into it.

use crate::{invalid, text, Mwaa, Place};
use bytes::Bytes;
use mcle_cloud_aws::workload::{self, Identity};
use mcle_engine_compute::{
    app, ingress, staged::Staged, Compute, ComputeEngine, Observer, Restart, WorkloadSpec,
};
use mcle_sdk::traits::ImageRef;
use mcle_sdk::{CloudError, OpInput};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

const DEFAULT_IMAGE: &str = "apache/airflow:3.3.2";
const DAGS: &str = "/opt/airflow/dags";
const PORT: u16 = 8080;
const SYNC_EVERY: Duration = Duration::from_secs(30);
const MAX_DAG_FILES: usize = 1000;

/// Refuses settings that would change what runs and that MCLE cannot apply.
pub(crate) fn supported(detail: &Value) -> Result<(), CloudError> {
    for member in [
        "PluginsS3Path",
        "RequirementsS3Path",
        "StartupScriptS3Path",
        "Teams",
        "IdentityCenterConfiguration",
    ] {
        if !detail[member].is_null() {
            return Err(invalid(format!(
                "MCLE cannot apply {member} to a running environment."
            )));
        }
    }
    if !text(&detail["AirflowVersion"]).starts_with("3.") {
        return Err(invalid("MCLE runs Airflow 3 only."));
    }
    let auth = detail["AirflowConfigurationOptions"]
        .as_object()
        .into_iter()
        .flatten()
        .find(|(k, _)| k.starts_with("core.simple_auth_manager") || *k == "core.auth_manager");
    match auth {
        Some((k, _)) => Err(invalid(format!("MCLE sets authentication itself: {k}."))),
        None => Ok(()),
    }
}

/// The DAG folder of one running environment.
pub(crate) struct Dags {
    staged: Staged,
    identity: Identity,
    bucket: String,
    prefix: String,
    /// What was written, by relative path, with its digest.
    written: Mutex<BTreeMap<String, String>>,
}

impl Dags {
    async fn sync(&self, service: &Mwaa) -> Result<(), String> {
        let keys = workload::list_keys(
            &service.host,
            &self.identity,
            &self.bucket,
            &self.prefix,
            MAX_DAG_FILES,
        )
        .await
        .map_err(|e| format!("cannot list the DAGs: {}", e.message))?;
        let mut found = BTreeMap::new();
        for key in keys {
            let Some(relative) = key.strip_prefix(&self.prefix) else {
                continue;
            };
            if relative.is_empty() || relative.ends_with('/') {
                continue;
            }
            let data = workload::get_object(&service.host, &self.identity, &self.bucket, &key)
                .await
                .map_err(|e| format!("cannot read {key}: {}", e.message))?;
            found.insert(relative.to_string(), data);
        }
        let mut written = self.written.lock().unwrap_or_else(|p| p.into_inner());
        let dir = self.staged.dir("dags")?;
        written.retain(|path, _| {
            let keep = found.contains_key(path);
            if !keep {
                // Only paths `Staged::write` accepted are recorded.
                let _ = std::fs::remove_file(dir.join(path));
            }
            keep
        });
        for (path, data) in found {
            let digest = mcle_cloud_aws::md5::hex(&data);
            if written.get(&path) != Some(&digest) {
                self.staged.write("dags", &path, &data)?;
                written.insert(path, digest);
            }
        }
        Ok(())
    }
}

/// Copies changed DAGs for as long as the environment's container holds the folder.
async fn keep_synced(service: Weak<Mwaa>, dags: Weak<Dags>) {
    loop {
        tokio::time::sleep(SYNC_EVERY).await;
        let (Some(service), Some(dags)) = (service.upgrade(), dags.upgrade()) else {
            return;
        };
        let _ = dags.sync(&service).await;
    }
}

struct Watch {
    service: Weak<Mwaa>,
    identity: Identity,
    group: Option<String>,
    stream: String,
    created: Mutex<bool>,
    /// Holds the folder while the container may still be reading it.
    _dags: Arc<Dags>,
}

#[async_trait::async_trait]
impl Observer for Watch {
    async fn log(&self, _instance: &str, _container: &str, lines: Vec<String>) {
        let (Some(service), Some(group)) = (self.service.upgrade(), &self.group) else {
            return;
        };
        let create = !std::mem::replace(
            &mut *self.created.lock().unwrap_or_else(|p| p.into_inner()),
            true,
        );
        workload::write_log(
            &service.host,
            &self.identity,
            group,
            &self.stream,
            create,
            lines,
        )
        .await;
    }
}

impl Mwaa {
    fn dags(&self, place: &Place, detail: &Value) -> Result<Dags, String> {
        let name = text(&detail["Name"]);
        let path = text(&detail["DagS3Path"]).trim_matches('/');
        Ok(Dags {
            staged: Staged::new()?,
            identity: Identity::of_role(
                &place.sb,
                text(&detail["ExecutionRoleArn"]),
                "airflow",
                name,
                &place.arn(name),
            ),
            bucket: text(&detail["SourceBucketArn"])
                .trim_start_matches("arn:aws:s3:::")
                .to_string(),
            prefix: format!("{path}/"),
            written: Mutex::default(),
        })
    }

    /// Replaces what runs the environment with a container of its current settings.
    pub(crate) async fn launch(self: &Arc<Self>, place: &Place, name: &str) {
        let (key, detail, old) = {
            let _guard = self.lock();
            let Ok(mut record) = self.environment(place, name) else {
                return;
            };
            let old = record["workload"].as_str().map(str::to_string);
            let key = format!(
                "mwaa/{}/{}/{name}/{}",
                place.account,
                place.region,
                self.host.ids.alnum(12)
            );
            record["workload"] = json!(key);
            let _ = self.save(place, &record);
            (key, record["detail"].clone(), old)
        };
        if let Some(old) = old {
            Compute::of(&self.host).delete(&place.sb, &old).await;
        }
        if let Err(why) = self.container(place, &key, &detail).await {
            let _guard = self.lock();
            if let Ok(mut record) = self.environment(place, name) {
                let failed = match record["detail"]["Status"] == "UPDATING" {
                    true => "UPDATE_FAILED",
                    false => "CREATE_FAILED",
                };
                record["detail"]["Status"] = json!(failed);
                record["detail"]["LastUpdate"] = json!({"Status": "FAILED",
                    "CreatedAt": self.now(),
                    "Error": {"ErrorCode": "InternalError", "ErrorMessage": why}});
                let _ = self.save(place, &record);
            }
        }
    }

    async fn container(
        self: &Arc<Self>,
        place: &Place,
        key: &str,
        detail: &Value,
    ) -> Result<(), String> {
        let dags = Arc::new(self.dags(place, detail)?);
        let mount = dags.staged.mount("dags", DAGS, true)?;
        dags.sync(self).await?;
        let role = text(&detail["ExecutionRoleArn"]);
        let mut env = workload::environment(&self.host, &dags.identity, Some(role));
        for (k, v) in detail["AirflowConfigurationOptions"]
            .as_object()
            .into_iter()
            .flatten()
        {
            if let Some((section, option)) = k.split_once('.') {
                let name = format!("AIRFLOW__{section}__{option}").to_ascii_uppercase();
                env.insert(name.replace(['.', '-'], "_"), text(v).to_string());
            }
        }
        for (k, v) in [
            ("AIRFLOW__CORE__LOAD_EXAMPLES", "False"),
            ("AIRFLOW__CORE__SIMPLE_AUTH_MANAGER_ALL_ADMINS", "True"),
            ("AIRFLOW__API__PORT", "8080"),
            ("PORT", "8080"),
        ] {
            env.insert(k.into(), v.into());
        }
        let image = std::env::var("MCLE_AIRFLOW_IMAGE")
            .ok()
            .filter(|i| !i.is_empty())
            .unwrap_or_else(|| DEFAULT_IMAGE.into());
        let mut airflow = app::container(
            "airflow",
            ImageRef {
                reference: image,
                auth: None,
            },
            Vec::new(),
            vec!["standalone".into()],
            env,
            app::limits(2 << 30, 0.0),
        );
        airflow.mounts = vec![mount];
        let logs = &detail["LoggingConfiguration"]["SchedulerLogs"];
        let group = (logs["Enabled"] == true)
            .then(|| format!("airflow-{}-Scheduler", text(&detail["Name"])));
        let spec = WorkloadSpec {
            containers: vec![airflow],
            replicas: 1,
            ingress_port: Some(PORT),
            restart: Restart::Always,
            observer: Some(Arc::new(Watch {
                service: Arc::downgrade(self),
                identity: dags.identity.clone(),
                group,
                stream: "standalone".into(),
                created: Mutex::new(false),
                _dags: dags.clone(),
            })),
            ..Default::default()
        };
        Compute::of(&self.host)
            .apply(&place.sb, key, spec)
            .await
            .map_err(|e| e.message)?;
        tokio::spawn(keep_synced(Arc::downgrade(self), Arc::downgrade(&dags)));
        Ok(())
    }

    /// Marks environments whose container has started, or is gone.
    pub(crate) fn refresh(&self, place: &Place) {
        let _guard = self.lock();
        let compute = Compute::of(&self.host);
        if !compute.available() {
            return;
        }
        for (_, mut record) in self.environments.list(&place.sb, &place.key("")) {
            let status = text(&record["detail"]["Status"]);
            if !["CREATING", "UPDATING", "AVAILABLE"].contains(&status) {
                continue;
            }
            let next = match compute.status(&place.sb, text(&record["workload"])) {
                Some(s) if s.running > 0 && status != "AVAILABLE" => "AVAILABLE",
                // Nothing holds it: MCLE restarted or the state was reset.
                None if status == "AVAILABLE" => "UNAVAILABLE",
                _ => continue,
            };
            record["detail"]["Status"] = json!(next);
            let _ = self.save(place, &record);
        }
    }

    async fn upstream(&self, place: &Place, record: &Value, wait: Duration) -> Option<SocketAddr> {
        let compute = Compute::of(&self.host);
        let key = record["workload"].as_str()?;
        compute.upstream(&place.sb, key, Some(PORT), wait).await
    }

    pub(crate) async fn address(&self, place: &Place, record: &Value) -> Option<String> {
        let to = self.upstream(place, record, Duration::ZERO).await?;
        Some(to.to_string())
    }

    /// The host and port of a running environment's web server.
    pub(crate) async fn running(&self, place: &Place, name: &str) -> Result<String, CloudError> {
        let record = self.environment(place, name)?;
        self.address(place, &record).await.ok_or_else(|| {
            invalid(format!(
                "Environment {name} has no running web server. MCLE runs one only with --sidecars."
            ))
        })
    }

    /// Calls Airflow's REST API of a running environment.
    pub(crate) async fn invoke(
        &self,
        place: &Place,
        name: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        self.running(place, name).await?;
        let record = self.environment(place, name)?;
        let wait = Duration::from_secs(60);
        let to = self
            .upstream(place, &record, wait)
            .await
            .ok_or_else(|| invalid("The web server is not running."))?;
        let path = text(&body["Path"]);
        let method = text(&body["Method"]);
        let plain = |c: char| !c.is_control() && c != ' ' && c != '?' && c != '#';
        if !path.starts_with('/') || !path.chars().all(plain) {
            return Err(invalid("Path must begin with / and hold no query."));
        }
        if !["GET", "PUT", "POST", "PATCH", "DELETE"].contains(&method) {
            return Err(invalid("Method is not valid."));
        }
        let mut query = Vec::new();
        for (k, v) in body["QueryParameters"].as_object().into_iter().flatten() {
            let values = match v.as_array() {
                Some(a) => a.clone(),
                None => vec![v.clone()],
            };
            for v in values {
                let v = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                query.push((k.clone(), v));
            }
        }
        let mut headers = vec![
            ("host".to_string(), to.to_string()),
            ("accept".to_string(), "application/json".to_string()),
        ];
        // With every user an admin, Airflow hands out a token without credentials.
        let login = request(
            "GET",
            "/auth/token",
            Vec::new(),
            headers.clone(),
            &Value::Null,
        );
        let (_, token) = answer(ingress::forward(to, &login, "/auth/token", wait).await)?;
        if let Some(token) = token["access_token"].as_str() {
            headers.push(("authorization".into(), format!("Bearer {token}")));
        }
        let path = format!("/api/v2{path}");
        let call = request(method, &path, query, headers, &body["Body"]);
        let (status, response) = answer(ingress::forward(to, &call, &path, wait).await)?;
        let failed = match status {
            400..=499 => "RestApiClientException",
            500.. => "RestApiServerException",
            _ => {
                return Ok(json!({"RestApiStatusCode": status, "RestApiResponse": response}));
            }
        };
        Err(CloudError::invalid(format!("Airflow answered {status}: {response}")).with_code(failed))
    }
}

fn request(
    method: &str,
    path: &str,
    query: Vec<(String, String)>,
    mut headers: Vec<(String, String)>,
    body: &Value,
) -> OpInput {
    let raw = match body.is_null() {
        true => Bytes::new(),
        false => {
            headers.push(("content-type".into(), "application/json".into()));
            Bytes::from(body.to_string())
        }
    };
    OpInput {
        method: method.into(),
        path: path.into(),
        query,
        path_params: Vec::new(),
        headers,
        body: Value::Null,
        raw,
    }
}

fn answer(output: mcle_sdk::OpOutput) -> Result<(u16, Value), CloudError> {
    let data = match &output.body {
        mcle_sdk::Body::Bytes { data, .. } => data.clone(),
        _ => Bytes::new(),
    };
    let value =
        serde_json::from_slice(&data).unwrap_or_else(|_| json!(String::from_utf8_lossy(&data)));
    Ok((output.status, value))
}
