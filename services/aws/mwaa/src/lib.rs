#![forbid(unsafe_code)]
//! Amazon Managed Workflows for Apache Airflow: environments and their tags. With `--sidecars`
//! each environment runs on the Apache Airflow image with the DAGs of its bucket.

#[path = "../gen/mod.rs"]
pub mod gen;

mod run;

use mcle_cloud_aws::targets::pass_role;
use mcle_engine_compute::{Compute, ComputeEngine};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, MutexGuard};

const PAGE: usize = 25;
const CLASSES: [&str; 6] = [
    "mw1.micro",
    "mw1.small",
    "mw1.medium",
    "mw1.large",
    "mw1.xlarge",
    "mw1.2xlarge",
];
const DEFAULT_VERSION: &str = "3.0.6";
const LOG_MODULES: [(&str, &str); 5] = [
    ("DagProcessingLogs", "DAGProcessing"),
    ("SchedulerLogs", "Scheduler"),
    ("WebserverLogs", "WebServer"),
    ("WorkerLogs", "Worker"),
    ("TaskLogs", "Task"),
];
/// Members of a request that are kept and shown as they were given.
const PLAIN: [&str; 24] = [
    "ExecutionRoleArn",
    "SourceBucketArn",
    "DagS3Path",
    "NetworkConfiguration",
    "PluginsS3Path",
    "PluginsS3ObjectVersion",
    "RequirementsS3Path",
    "RequirementsS3ObjectVersion",
    "StartupScriptS3Path",
    "StartupScriptS3ObjectVersion",
    "AirflowConfigurationOptions",
    "EnvironmentClass",
    "MaxWorkers",
    "MinWorkers",
    "KmsKey",
    "AirflowVersion",
    "WeeklyMaintenanceWindowStart",
    "WebserverAccessMode",
    "Schedulers",
    "EndpointManagement",
    "MinWebservers",
    "MaxWebservers",
    "IdentityCenterConfiguration",
    "Teams",
];

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Service(Arc::new(Mwaa {
        host: host.clone(),
        environments: Store::new(host.state.clone(), "mwaa"),
        lock: Mutex::new(()),
    })))
}

#[derive(Clone)]
pub(crate) struct Place {
    pub sb: SandboxId,
    pub account: String,
    pub region: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Place {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Place {
            sb: ctx.sandbox.clone(),
            account,
            region,
        }
    }

    pub fn key(&self, name: &str) -> String {
        format!("{}/{}/{name}", self.account, self.region)
    }

    pub fn arn(&self, name: &str) -> String {
        format!(
            "arn:aws:airflow:{}:{}:environment/{name}",
            self.region, self.account
        )
    }
}

/// One record per environment: `detail` as `GetEnvironment` shows it, and what runs it.
pub(crate) struct Mwaa {
    pub host: Host,
    pub environments: Store<Value>,
    lock: Mutex<()>,
}

struct Service(Arc<Mwaa>);

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

pub(crate) fn missing(name: &str) -> CloudError {
    CloudError::new(
        ErrorKind::NotFound,
        format!("Environment {name} was not found."),
    )
    .with_code("ResourceNotFoundException")
}

pub(crate) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn logging(place: &Place, name: &str, given: &Value, old: &Value) -> Result<Value, CloudError> {
    let mut out = Map::new();
    for (member, suffix) in LOG_MODULES {
        let mut module = match old[member].is_object() {
            true => old[member].clone(),
            false => json!({"Enabled": false, "LogLevel": "INFO"}),
        };
        if given[member].is_object() {
            let level = text(&given[member]["LogLevel"]);
            if !["CRITICAL", "ERROR", "WARNING", "INFO", "DEBUG"].contains(&level) {
                return Err(invalid(format!("{member} needs a LogLevel.")));
            }
            module = json!({"Enabled": given[member]["Enabled"] == true, "LogLevel": level});
        }
        if module["Enabled"] == true {
            module["CloudWatchLogGroupArn"] = json!(format!(
                "arn:aws:logs:{}:{}:log-group:airflow-{name}-{suffix}",
                place.region, place.account
            ));
        }
        out.insert(member.into(), module);
    }
    Ok(Value::Object(out))
}

/// Checks the settings an environment would have.
fn check(detail: &Value) -> Result<(), CloudError> {
    if !text(&detail["SourceBucketArn"]).starts_with("arn:aws:s3:::") {
        return Err(invalid("SourceBucketArn must be the ARN of a bucket."));
    }
    if text(&detail["DagS3Path"]).is_empty() {
        return Err(invalid("DagS3Path is required."));
    }
    let class = text(&detail["EnvironmentClass"]);
    if !CLASSES.contains(&class) {
        return Err(invalid(format!("EnvironmentClass {class:?} is not valid.")));
    }
    let network = &detail["NetworkConfiguration"];
    let count = |member: &str| network[member].as_array().map_or(0, Vec::len);
    if count("SubnetIds") != 2 || !(1..=5).contains(&count("SecurityGroupIds")) {
        return Err(invalid(
            "NetworkConfiguration needs two SubnetIds and one to five SecurityGroupIds.",
        ));
    }
    let workers = |m: &str| detail[m].as_u64().unwrap_or_default();
    if workers("MinWorkers") > workers("MaxWorkers") {
        return Err(invalid("MinWorkers must not exceed MaxWorkers."));
    }
    let mode = text(&detail["WebserverAccessMode"]);
    if !["PRIVATE_ONLY", "PUBLIC_ONLY", "PUBLIC_AND_PRIVATE"].contains(&mode) {
        return Err(invalid("WebserverAccessMode is not valid."));
    }
    for (k, v) in detail["AirflowConfigurationOptions"]
        .as_object()
        .into_iter()
        .flatten()
    {
        if !k.contains('.') || !v.is_string() || text(v).contains('\n') {
            return Err(invalid(format!(
                "AirflowConfigurationOptions {k:?} must be section.key with a one-line value."
            )));
        }
    }
    Ok(())
}

fn merge_tags(old: &Value, given: &Value) -> Result<Value, CloudError> {
    let mut tags = old.as_object().cloned().unwrap_or_default();
    for (k, v) in given.as_object().into_iter().flatten() {
        if k.is_empty() || k.len() > 128 || k.starts_with("aws:") || text(v).len() > 256 {
            return Err(invalid(format!("Invalid tag: {k}")));
        }
        tags.insert(k.clone(), v.clone());
    }
    if tags.len() > 50 {
        return Err(invalid("An environment can have at most 50 tags."));
    }
    Ok(Value::Object(tags))
}

impl Mwaa {
    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn now(&self) -> f64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as f64 / 1000.0
    }

    pub(crate) fn environment(&self, place: &Place, name: &str) -> Result<Value, CloudError> {
        self.environments
            .get(&place.sb, &place.key(name))
            .ok_or_else(|| missing(name))
    }

    pub(crate) fn save(&self, place: &Place, record: &Value) -> Result<(), CloudError> {
        let name = text(&record["detail"]["Name"]);
        self.environments.put(&place.sb, &place.key(name), record)?;
        Ok(())
    }

    async fn create(
        self: &Arc<Self>,
        ctx: &RequestContext,
        name: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let place = Place::of(ctx);
        let named = name.starts_with(|c: char| c.is_ascii_alphabetic())
            && name.len() <= 80
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
        if !named {
            return Err(invalid("Name is not valid."));
        }
        let mut detail = json!({
            "Name": name, "Arn": place.arn(name), "Status": "AVAILABLE", "CreatedAt": self.now(),
            "EnvironmentClass": "mw1.small", "MaxWorkers": 10, "MinWorkers": 1, "Schedulers": 2,
            "MaxWebservers": 2, "MinWebservers": 2, "AirflowVersion": DEFAULT_VERSION,
            "WebserverAccessMode": "PRIVATE_ONLY", "EndpointManagement": "SERVICE",
            "WeeklyMaintenanceWindowStart": "SUN:03:30", "AirflowConfigurationOptions": {},
            "ServiceRoleArn": format!(
                "arn:aws:iam::{}:role/aws-service-role/airflow.amazonaws.com/\
                 AWSServiceRoleForAmazonMWAA",
                place.account
            ),
        });
        for member in PLAIN {
            if !body[member].is_null() {
                detail[member] = body[member].clone();
            }
        }
        check(&detail)?;
        // Clients read LastUpdate of every environment.
        detail["LastUpdate"] = json!({"Status": "SUCCESS", "CreatedAt": detail["CreatedAt"]});
        detail["LoggingConfiguration"] =
            logging(&place, name, &body["LoggingConfiguration"], &Value::Null)?;
        let role = text(&detail["ExecutionRoleArn"]).to_string();
        pass_role(&self.host, ctx, &role, "airflow.amazonaws.com").await?;
        let tags = merge_tags(&Value::Null, &body["Tags"])?;
        let runs = Compute::of(&self.host).available();
        if runs {
            run::supported(&detail)?;
            detail["Status"] = json!("CREATING");
        }
        {
            let _guard = self.lock();
            if self.environment(&place, name).is_ok() {
                return Err(invalid(format!("Environment {name} already exists.")));
            }
            self.save(&place, &json!({"detail": detail, "tags": tags}))?;
        }
        if runs {
            self.launch(&place, name).await;
        }
        Ok(json!({"Arn": place.arn(name)}))
    }

    async fn update(
        self: &Arc<Self>,
        ctx: &RequestContext,
        name: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let place = Place::of(ctx);
        let mut detail = self.environment(&place, name)?["detail"].clone();
        if !["AVAILABLE", "UNAVAILABLE", "UPDATE_FAILED"].contains(&text(&detail["Status"])) {
            return Err(invalid(format!(
                "Environment {name} is {}.",
                text(&detail["Status"])
            )));
        }
        for member in PLAIN {
            if member == "KmsKey" || member == "EndpointManagement" || body[member].is_null() {
                continue;
            }
            if member == "NetworkConfiguration" {
                for (k, v) in body[member].as_object().into_iter().flatten() {
                    detail[member][k] = v.clone();
                }
            } else {
                detail[member] = body[member].clone();
            }
        }
        check(&detail)?;
        detail["LoggingConfiguration"] = logging(
            &place,
            name,
            &body["LoggingConfiguration"],
            &detail["LoggingConfiguration"],
        )?;
        if let Some(role) = body["ExecutionRoleArn"].as_str() {
            pass_role(&self.host, ctx, role, "airflow.amazonaws.com").await?;
        }
        let runs = Compute::of(&self.host).available();
        if runs {
            run::supported(&detail)?;
            detail["Status"] = json!("UPDATING");
        }
        detail["LastUpdate"] = json!({"Status": "SUCCESS", "CreatedAt": self.now()});
        {
            let _guard = self.lock();
            let mut record = self.environment(&place, name)?;
            record["detail"] = detail;
            self.save(&place, &record)?;
        }
        if runs {
            self.launch(&place, name).await;
        }
        Ok(json!({"Arn": place.arn(name)}))
    }

    async fn delete(&self, place: &Place, name: &str) -> Result<Value, CloudError> {
        let record = {
            let _guard = self.lock();
            let record = self.environment(place, name)?;
            self.environments.delete(&place.sb, &place.key(name));
            record
        };
        if let Some(key) = record["workload"].as_str() {
            Compute::of(&self.host).delete(&place.sb, key).await;
        }
        Ok(json!({}))
    }

    fn list(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let names: Vec<Value> = self
            .environments
            .list(&place.sb, &place.key(""))
            .into_iter()
            .map(|(_, e)| e["detail"]["Name"].clone())
            .collect();
        let start = match input.query("NextToken") {
            None => 0,
            Some(t) => t
                .parse::<usize>()
                .map_err(|_| invalid("NextToken is not valid."))?,
        };
        let size = input
            .query("MaxResults")
            .and_then(|n| n.parse::<usize>().ok())
            .map_or(PAGE, |n| n.clamp(1, PAGE));
        let end = names.len().min(start.saturating_add(size));
        let mut out = json!({"Environments": names.get(start..end).unwrap_or_default()});
        if end < names.len() {
            out["NextToken"] = json!(end.to_string());
        }
        Ok(out)
    }

    fn tags(&self, place: &Place, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let arn = input.param("ResourceArn").unwrap_or_default();
        let name = arn
            .strip_prefix(&place.arn(""))
            .ok_or_else(|| missing(arn))?;
        let mut record = self.environment(place, name)?;
        match op {
            "TagResource" => record["tags"] = merge_tags(&record["tags"], &input.body["Tags"])?,
            "UntagResource" => {
                let keys: Vec<&str> = input
                    .query
                    .iter()
                    .filter(|(k, _)| k == "tagKeys")
                    .map(|(_, v)| v.as_str())
                    .collect();
                if let Some(tags) = record["tags"].as_object_mut() {
                    tags.retain(|k, _| !keys.contains(&k.as_str()));
                }
            }
            _ => return Ok(json!({"Tags": record["tags"]})),
        }
        self.save(place, &record)?;
        Ok(json!({}))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Service {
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
        let s = &self.0;
        let place = Place::of(ctx);
        let name = input.param("Name").unwrap_or_default();
        s.refresh(&place);
        Ok(OpOutput::json(match meta.name {
            "CreateEnvironment" => s.create(ctx, name, &input.body).await?,
            "GetEnvironment" => {
                let record = s.environment(&place, name)?;
                let mut detail = record["detail"].clone();
                detail["Tags"] = record["tags"].clone();
                if let Some(at) = s.address(&place, &record).await {
                    detail["WebserverUrl"] = json!(at);
                }
                json!({ "Environment": detail })
            }
            "ListEnvironments" => s.list(&place, &input)?,
            "UpdateEnvironment" => s.update(ctx, name, &input.body).await?,
            "DeleteEnvironment" => s.delete(&place, name).await?,
            "CreateCliToken" => {
                let host = s.running(&place, name).await?;
                json!({"CliToken": s.host.ids.alnum(64), "WebServerHostname": host})
            }
            "CreateWebLoginToken" => {
                let host = s.running(&place, name).await?;
                json!({"WebToken": s.host.ids.alnum(64), "WebServerHostname": host,
                       "IamIdentity": ctx.principal.id, "AirflowIdentity": "admin"})
            }
            "InvokeRestApi" => s.invoke(&place, name, &input.body).await?,
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                s.tags(&place, meta.name, &input)?
            }
            name => return Err(CloudError::not_implemented("mwaa", name)),
        }))
    }
}
