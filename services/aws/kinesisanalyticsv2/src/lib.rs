#![forbid(unsafe_code)]
//! Amazon Managed Service for Apache Flink: applications with their versions, snapshots, inputs,
//! outputs and operations. With `--sidecars` a Flink application runs on the Apache Flink image.

#[path = "../gen/mod.rs"]
pub mod gen;

mod config;
mod run;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, MutexGuard};

const PAGE: usize = 50;

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Service(Arc::new(Flink {
        host: host.clone(),
        apps: Store::new(host.state.clone(), "kinesisanalyticsv2"),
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
            "arn:aws:kinesisanalytics:{}:{}:application/{name}",
            self.region, self.account
        )
    }
}

/// An application is one record: `detail` as the API shows it, with earlier versions,
/// snapshots, operations and tags beside it.
pub(crate) struct Flink {
    pub host: Host,
    pub apps: Store<Value>,
    lock: Mutex<()>,
}

struct Service(Arc<Flink>);

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidArgumentException")
}

pub(crate) fn not_now(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidRequestException")
}

pub(crate) fn in_use(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ResourceInUseException")
}

pub(crate) fn missing(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ResourceNotFoundException")
}

pub(crate) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

pub(crate) fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn page(body: &Value, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let start = match body["NextToken"].as_str() {
        None | Some("") => 0,
        Some(t) => t
            .parse::<usize>()
            .map_err(|_| invalid("NextToken is not valid."))?,
    };
    let size = body["Limit"]
        .as_u64()
        .map_or(PAGE, |n| (n as usize).clamp(1, PAGE));
    let end = items.len().min(start.saturating_add(size));
    let mut out = json!({ member: items.get(start..end).unwrap_or_default() });
    if end < items.len() {
        out["NextToken"] = json!(end.to_string());
    }
    Ok(out)
}

fn merge_tags(old: &Value, given: &Value) -> Result<Value, CloudError> {
    let mut tags: std::collections::BTreeMap<String, Value> = list(old)
        .iter()
        .map(|t| (text(&t["Key"]).to_string(), t["Value"].clone()))
        .collect();
    for t in list(given) {
        let k = text(&t["Key"]);
        if k.is_empty() || k.len() > 128 || k.starts_with("aws:") || text(&t["Value"]).len() > 256 {
            return Err(invalid(format!("Invalid tag: {k}")));
        }
        tags.insert(k.into(), json!(text(&t["Value"])));
    }
    if tags.len() > 50 {
        return Err(
            CloudError::invalid("An application can have at most 50 tags.")
                .with_code("TooManyTagsException"),
        );
    }
    Ok(json!(tags
        .into_iter()
        .map(|(k, v)| json!({"Key": k, "Value": v}))
        .collect::<Vec<_>>()))
}

impl Flink {
    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn now(&self) -> f64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as f64 / 1000.0
    }

    pub(crate) fn app(&self, place: &Place, name: &str) -> Result<Value, CloudError> {
        self.apps
            .get(&place.sb, &place.key(name))
            .ok_or_else(|| missing(format!("Application {name} was not found.")))
    }

    pub(crate) fn save(&self, place: &Place, app: &Value) -> Result<(), CloudError> {
        let name = text(&app["detail"]["ApplicationName"]);
        self.apps.put(&place.sb, &place.key(name), app)?;
        Ok(())
    }

    /// Records an operation and returns its id.
    pub(crate) fn operation(&self, app: &mut Value, kind: &str) -> String {
        let id = self.host.ids.alnum(32);
        let now = self.now();
        let entry = json!({"Operation": kind, "OperationId": id, "StartTime": now,
                           "EndTime": now, "OperationStatus": "SUCCESSFUL"});
        let mut all = list(&app["operations"]).to_vec();
        all.insert(0, entry);
        all.truncate(100);
        app["operations"] = json!(all);
        id
    }

    /// Makes `detail` the next version, keeping the one it replaces.
    pub(crate) fn bump(&self, app: &mut Value, previous: Value) {
        let mut versions = list(&app["versions"]).to_vec();
        let old = previous["ApplicationVersionId"].as_u64().unwrap_or(1);
        versions.push(previous);
        app["versions"] = json!(versions);
        let next = old + 1;
        let now = self.now();
        let detail = &mut app["detail"];
        detail["ApplicationVersionId"] = json!(next);
        detail["ApplicationVersionUpdatedFrom"] = json!(old);
        detail["ApplicationVersionCreateTimestamp"] = json!(now);
        detail["LastUpdateTimestamp"] = json!(now);
        detail["ConditionalToken"] = json!(self.host.ids.alnum(32));
        if let Some(o) = detail.as_object_mut() {
            o.remove("ApplicationVersionRolledBackFrom");
        }
    }

    async fn create(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let place = Place::of(ctx);
        let name = text(&body["ApplicationName"]);
        let ok = (1..=128).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c));
        if !ok {
            return Err(invalid("ApplicationName is not valid."));
        }
        let runtime = text(&body["RuntimeEnvironment"]);
        config::check_runtime(runtime)?;
        let role = text(&body["ServiceExecutionRole"]);
        if role.is_empty() {
            return Err(invalid("ServiceExecutionRole is required."));
        }
        mcle_cloud_aws::targets::pass_role(&self.host, ctx, role, "kinesisanalytics.amazonaws.com")
            .await?;
        if self.apps.get(&place.sb, &place.key(name)).is_some() {
            return Err(in_use(format!("Application {name} already exists.")));
        }
        let now = self.now();
        let mut detail = json!({
            "ApplicationARN": place.arn(name), "ApplicationName": name,
            "RuntimeEnvironment": runtime, "ServiceExecutionRole": role,
            "ApplicationStatus": "READY", "ApplicationVersionId": 1,
            "CreateTimestamp": now, "LastUpdateTimestamp": now,
            "ApplicationVersionCreateTimestamp": now,
            "ConditionalToken": self.host.ids.alnum(32),
            "ApplicationMode": body["ApplicationMode"].as_str()
                .unwrap_or(if runtime.starts_with("ZEPPELIN") { "INTERACTIVE" } else { "STREAMING" }),
        });
        if let Some(d) = body["ApplicationDescription"].as_str() {
            detail["ApplicationDescription"] = json!(d);
        }
        detail["ApplicationConfigurationDescription"] = self
            .describe_configuration(
                &place,
                name,
                runtime,
                role,
                &body["ApplicationConfiguration"],
            )
            .await?;
        let mut logging = Vec::new();
        for option in list(&body["CloudWatchLoggingOptions"]) {
            logging.push(self.logging_option(option)?);
        }
        if !logging.is_empty() {
            detail["CloudWatchLoggingOptionDescriptions"] = json!(logging);
        }
        let app = json!({"detail": detail, "tags": merge_tags(&Value::Null, &body["Tags"])?,
                         "versions": [], "snapshots": [], "operations": []});
        let _guard = self.lock();
        if self.apps.get(&place.sb, &place.key(name)).is_some() {
            return Err(in_use(format!("Application {name} already exists.")));
        }
        self.save(&place, &app)?;
        Ok(json!({"ApplicationDetail": app["detail"]}))
    }

    /// The application, whose version the request must name by number or token.
    pub(crate) fn current(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let app = self.app(place, text(&body["ApplicationName"]))?;
        let detail = &app["detail"];
        let version = body["CurrentApplicationVersionId"].as_u64();
        let token = body["ConditionalToken"].as_str();
        let fits = match (version, token) {
            (Some(v), _) => detail["ApplicationVersionId"] == v,
            (None, Some(t)) => detail["ConditionalToken"] == t,
            (None, None) => {
                return Err(invalid(
                    "Give CurrentApplicationVersionId or ConditionalToken.",
                ))
            }
        };
        if !fits {
            return Err(
                CloudError::invalid("The application was changed by another request.")
                    .with_code("ConcurrentModificationException"),
            );
        }
        Ok(app)
    }

    fn delete(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let name = text(&body["ApplicationName"]);
        let app = self.app(place, name)?;
        let created = app["detail"]["CreateTimestamp"]
            .as_f64()
            .unwrap_or_default();
        let given = body["CreateTimestamp"]
            .as_f64()
            .ok_or_else(|| invalid("CreateTimestamp is required."))?;
        // Clients keep whole seconds or milliseconds.
        if (given - created).abs() >= 1.0 {
            return Err(invalid("CreateTimestamp does not match the application."));
        }
        self.stop_containers(place, name);
        self.apps.delete(&place.sb, &place.key(name));
        Ok(json!({}))
    }

    fn list_apps(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let apps = self
            .apps
            .list(&place.sb, &place.key(""))
            .into_iter()
            .map(|(_, a)| {
                let d = &a["detail"];
                json!({"ApplicationName": d["ApplicationName"], "ApplicationARN": d["ApplicationARN"],
                       "ApplicationStatus": d["ApplicationStatus"],
                       "ApplicationVersionId": d["ApplicationVersionId"],
                       "RuntimeEnvironment": d["RuntimeEnvironment"],
                       "ApplicationMode": d["ApplicationMode"]})
            })
            .collect();
        page(body, "ApplicationSummaries", apps)
    }

    fn snapshot(&self, place: &Place, op: &str, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let mut app = self.app(place, text(&body["ApplicationName"]))?;
        let mut snapshots = list(&app["snapshots"]).to_vec();
        let name = text(&body["SnapshotName"]);
        let at = snapshots.iter().position(|s| s["SnapshotName"] == name);
        let absent = || missing(format!("Snapshot {name} was not found."));
        match op {
            "CreateApplicationSnapshot" => {
                let detail = &app["detail"];
                let enabled = &detail["ApplicationConfigurationDescription"]
                    ["ApplicationSnapshotConfigurationDescription"]["SnapshotsEnabled"];
                if detail["ApplicationStatus"] != "RUNNING" {
                    return Err(not_now("The application must be running."));
                }
                if *enabled != true {
                    return Err(not_now("Snapshots are not enabled for the application."));
                }
                if name.is_empty() || name.len() > 256 || at.is_some() {
                    return Err(invalid("SnapshotName is required and must be new."));
                }
                let snapshot = json!({
                    "SnapshotName": name, "SnapshotStatus": "READY",
                    "ApplicationVersionId": detail["ApplicationVersionId"],
                    "RuntimeEnvironment": detail["RuntimeEnvironment"],
                    "SnapshotCreationTimestamp": self.now(),
                });
                snapshots.insert(0, snapshot);
                app["snapshots"] = json!(snapshots);
                self.save(place, &app)?;
                Ok(json!({}))
            }
            "DescribeApplicationSnapshot" => {
                let found = at.and_then(|i| snapshots.get(i)).ok_or_else(absent)?;
                Ok(json!({ "SnapshotDetails": found }))
            }
            "DeleteApplicationSnapshot" => {
                let i = at.ok_or_else(absent)?;
                let given = body["SnapshotCreationTimestamp"].as_f64();
                let made = snapshots
                    .get(i)
                    .and_then(|s| s["SnapshotCreationTimestamp"].as_f64());
                if given.zip(made).is_none_or(|(g, m)| (g - m).abs() >= 1.0) {
                    return Err(invalid("SnapshotCreationTimestamp does not match."));
                }
                snapshots.remove(i);
                app["snapshots"] = json!(snapshots);
                self.save(place, &app)?;
                Ok(json!({}))
            }
            _ => page(body, "SnapshotSummaries", snapshots),
        }
    }

    fn history(&self, place: &Place, op: &str, body: &Value) -> Result<Value, CloudError> {
        let app = self.app(place, text(&body["ApplicationName"]))?;
        let mut versions = list(&app["versions"]).to_vec();
        versions.push(app["detail"].clone());
        match op {
            "ListApplicationVersions" => {
                let summaries = versions
                    .iter()
                    .rev()
                    .map(|v| {
                        json!({"ApplicationVersionId": v["ApplicationVersionId"],
                               "ApplicationStatus": v["ApplicationStatus"]})
                    })
                    .collect();
                page(body, "ApplicationVersionSummaries", summaries)
            }
            "DescribeApplicationVersion" => {
                let wanted = &body["ApplicationVersionId"];
                versions
                    .iter()
                    .find(|v| v["ApplicationVersionId"] == *wanted)
                    .map(|v| json!({ "ApplicationVersionDetail": v }))
                    .ok_or_else(|| missing(format!("Version {wanted} was not found.")))
            }
            "ListApplicationOperations" => {
                let found = list(&app["operations"])
                    .iter()
                    .filter(|o| {
                        ["Operation", "OperationStatus"]
                            .iter()
                            .all(|k| body[*k].is_null() || body[*k] == o[*k])
                    })
                    .cloned()
                    .collect();
                page(body, "ApplicationOperationInfoList", found)
            }
            _ => {
                let id = &body["OperationId"];
                list(&app["operations"])
                    .iter()
                    .find(|o| o["OperationId"] == *id)
                    .map(|o| json!({ "ApplicationOperationInfoDetails": o }))
                    .ok_or_else(|| missing("The operation was not found."))
            }
        }
    }

    fn tags(&self, place: &Place, op: &str, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let arn = text(&body["ResourceARN"]);
        let name = arn.strip_prefix(&place.arn("")).unwrap_or_default();
        let mut app = self.app(place, name)?;
        match op {
            "TagResource" => app["tags"] = merge_tags(&app["tags"], &body["Tags"])?,
            "UntagResource" => {
                let keys = list(&body["TagKeys"]);
                app["tags"] = json!(list(&app["tags"])
                    .iter()
                    .filter(|t| !keys.contains(&t["Key"]))
                    .collect::<Vec<_>>());
            }
            _ => return Ok(json!({"Tags": app["tags"]})),
        }
        self.save(place, &app)?;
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
        let b = &input.body;
        s.refresh(&place);
        let op = meta.name;
        Ok(OpOutput::json(match op {
            "CreateApplication" => s.create(ctx, b).await?,
            "DescribeApplication" => {
                let app = s.app(&place, text(&b["ApplicationName"]))?;
                json!({"ApplicationDetail": app["detail"]})
            }
            "ListApplications" => s.list_apps(&place, b)?,
            "DeleteApplication" => s.delete(&place, b)?,
            "UpdateApplication" => s.update(ctx, b).await?,
            "StartApplication" => s.start(&place, b).await?,
            "StopApplication" => s.stop(&place, b)?,
            "RollbackApplication" => s.rollback(&place, b).await?,
            "AddApplicationInput"
            | "AddApplicationOutput"
            | "DeleteApplicationOutput"
            | "AddApplicationReferenceDataSource"
            | "DeleteApplicationReferenceDataSource"
            | "AddApplicationInputProcessingConfiguration"
            | "DeleteApplicationInputProcessingConfiguration" => s.sql(&place, op, b)?,
            "AddApplicationCloudWatchLoggingOption"
            | "DeleteApplicationCloudWatchLoggingOption"
            | "AddApplicationVpcConfiguration"
            | "DeleteApplicationVpcConfiguration"
            | "UpdateApplicationMaintenanceConfiguration" => s.setting(&place, op, b)?,
            "CreateApplicationSnapshot"
            | "DescribeApplicationSnapshot"
            | "ListApplicationSnapshots"
            | "DeleteApplicationSnapshot" => s.snapshot(&place, op, b)?,
            "ListApplicationVersions"
            | "DescribeApplicationVersion"
            | "ListApplicationOperations"
            | "DescribeApplicationOperation" => s.history(&place, op, b)?,
            "TagResource" | "UntagResource" | "ListTagsForResource" => s.tags(&place, op, b)?,
            name => return Err(CloudError::not_implemented("kinesisanalyticsv2", name)),
        }))
    }
}
