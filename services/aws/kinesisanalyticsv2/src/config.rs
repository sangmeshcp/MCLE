//! An application's configuration: from the shapes of a request to the descriptions kept, and the
//! operations that change parts of it.

use crate::{invalid, list, missing, not_now, text, Flink, Place};
use base64::Engine as _;
use mcle_cloud_aws::workload::{self, Identity};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

const CONFIG: &str = "ApplicationConfigurationDescription";
const SQL: &str = "SqlApplicationConfigurationDescription";
const RUNTIMES: [&str; 14] = [
    "SQL-1_0",
    "FLINK-1_6",
    "FLINK-1_8",
    "ZEPPELIN-FLINK-1_0",
    "FLINK-1_11",
    "FLINK-1_13",
    "ZEPPELIN-FLINK-2_0",
    "FLINK-1_15",
    "ZEPPELIN-FLINK-3_0",
    "FLINK-1_18",
    "FLINK-1_19",
    "FLINK-1_20",
    "FLINK-2_2",
    "FLINK-2_3",
];

pub(crate) fn check_runtime(runtime: &str) -> Result<(), CloudError> {
    RUNTIMES
        .contains(&runtime)
        .then_some(())
        .ok_or_else(|| invalid(format!("RuntimeEnvironment {runtime:?} is not valid.")))
}

/// The bucket and key of the application's code, where it is in S3.
pub(crate) fn code_location(detail: &Value) -> Option<(String, String, Option<String>)> {
    let at = &detail[CONFIG]["ApplicationCodeConfigurationDescription"]["CodeContentDescription"]
        ["S3ApplicationCodeLocationDescription"];
    let bucket = text(&at["BucketARN"]).rsplit(':').next()?.to_string();
    let key = at["FileKey"].as_str()?.to_string();
    (!bucket.is_empty()).then(|| {
        let version = at["ObjectVersion"].as_str().map(str::to_string);
        (bucket, key, version)
    })
}

/// Settings of one Flink group, with the service's defaults unless `CUSTOM` replaces them.
fn group(given: &Value, defaults: Value) -> Result<Value, CloudError> {
    let mut out = defaults;
    match given["ConfigurationType"].as_str() {
        None if given.is_null() => {}
        Some("DEFAULT") => {}
        Some("CUSTOM") => {
            out["ConfigurationType"] = json!("CUSTOM");
            for (k, v) in given.as_object().into_iter().flatten() {
                out[k] = v.clone();
            }
        }
        _ => return Err(invalid("ConfigurationType must be DEFAULT or CUSTOM.")),
    }
    Ok(out)
}

fn flink_configuration(given: &Value) -> Result<Value, CloudError> {
    let parallelism = group(
        &given["ParallelismConfiguration"],
        json!({"ConfigurationType": "DEFAULT", "Parallelism": 1, "ParallelismPerKPU": 1,
               "AutoScalingEnabled": true}),
    )?;
    let mut parallelism = parallelism;
    if parallelism["Parallelism"].as_u64().is_none_or(|p| p == 0) {
        return Err(invalid("Parallelism must be at least 1."));
    }
    parallelism["CurrentParallelism"] = parallelism["Parallelism"].clone();
    Ok(json!({
        "CheckpointConfigurationDescription": group(
            &given["CheckpointConfiguration"],
            json!({"ConfigurationType": "DEFAULT", "CheckpointingEnabled": true,
                   "CheckpointInterval": 60000, "MinPauseBetweenCheckpoints": 5000}),
        )?,
        "MonitoringConfigurationDescription": group(
            &given["MonitoringConfiguration"],
            json!({"ConfigurationType": "DEFAULT", "MetricsLevel": "APPLICATION",
                   "LogLevel": "INFO"}),
        )?,
        "ParallelismConfigurationDescription": parallelism,
    }))
}

fn property_groups(given: &Value) -> Result<Value, CloudError> {
    let groups = list(&given["PropertyGroups"]);
    for g in groups {
        if text(&g["PropertyGroupId"]).is_empty() || !g["PropertyMap"].is_object() {
            return Err(invalid(
                "Each property group needs PropertyGroupId and PropertyMap.",
            ));
        }
    }
    Ok(json!({ "PropertyGroupDescriptions": groups }))
}

impl Flink {
    async fn code(
        &self,
        place: &Place,
        name: &str,
        role: &str,
        given: &Value,
    ) -> Result<Value, CloudError> {
        let kind = text(&given["CodeContentType"]);
        if !["ZIPFILE", "PLAINTEXT"].contains(&kind) {
            return Err(invalid("CodeContentType must be ZIPFILE or PLAINTEXT."));
        }
        let content = &given["CodeContent"];
        let mut described = json!({});
        let at = &content["S3ContentLocation"];
        let data = if let Some(text) = content["TextContent"].as_str() {
            described["TextContent"] = json!(text);
            Some(text.as_bytes().to_vec())
        } else if let Some(zip) = content["ZipFileContent"].as_str() {
            Some(
                base64::engine::general_purpose::STANDARD
                    .decode(zip)
                    .map_err(|_| invalid("ZipFileContent is not base64."))?,
            )
        } else if at.is_object() {
            if !at["ObjectVersion"].is_null() {
                return Err(invalid("MCLE reads the current version of the code only."));
            }
            let bucket = text(&at["BucketARN"])
                .rsplit(':')
                .next()
                .unwrap_or_default();
            let key = text(&at["FileKey"]);
            let identity =
                Identity::of_role(&place.sb, role, "kinesisanalytics", name, &place.arn(name));
            let data = workload::get_object(&self.host, &identity, bucket, key)
                .await
                .map_err(|e| {
                    CloudError::invalid(format!(
                        "The code at {bucket}/{key} cannot be read: {}",
                        e.message
                    ))
                    .with_code("CodeValidationException")
                })?;
            described["S3ApplicationCodeLocationDescription"] =
                json!({"BucketARN": at["BucketARN"], "FileKey": key});
            Some(data.to_vec())
        } else {
            None
        };
        let Some(data) = data else {
            return Err(invalid("CodeContent is required."));
        };
        described["CodeSize"] = json!(data.len());
        described["CodeMD5"] = json!(mcle_cloud_aws::md5::hex(&data));
        Ok(json!({"CodeContentType": kind, "CodeContentDescription": described}))
    }

    pub(crate) async fn describe_configuration(
        &self,
        place: &Place,
        name: &str,
        runtime: &str,
        role: &str,
        given: &Value,
    ) -> Result<Value, CloudError> {
        if !given["ZeppelinApplicationConfiguration"].is_null() {
            return Err(invalid(
                "MCLE does not keep Studio notebook configurations.",
            ));
        }
        let sql = runtime == "SQL-1_0";
        if sql && !given["FlinkApplicationConfiguration"].is_null()
            || !sql && !given["SqlApplicationConfiguration"].is_null()
        {
            return Err(invalid("The configuration does not fit the runtime."));
        }
        let mut out = json!({
            "ApplicationSnapshotConfigurationDescription": {"SnapshotsEnabled":
                given["ApplicationSnapshotConfiguration"]["SnapshotsEnabled"] == true},
            "ApplicationSystemRollbackConfigurationDescription": {"RollbackEnabled":
                given["ApplicationSystemRollbackConfiguration"]["RollbackEnabled"] == true},
        });
        if !given["ApplicationCodeConfiguration"].is_null() {
            out["ApplicationCodeConfigurationDescription"] = self
                .code(place, name, role, &given["ApplicationCodeConfiguration"])
                .await?;
        }
        if !sql {
            out["FlinkApplicationConfigurationDescription"] =
                flink_configuration(&given["FlinkApplicationConfiguration"])?;
        }
        if !given["EnvironmentProperties"].is_null() {
            out["EnvironmentPropertyDescriptions"] =
                property_groups(&given["EnvironmentProperties"])?;
        }
        if !given["ApplicationEncryptionConfiguration"].is_null() {
            out["ApplicationEncryptionConfigurationDescription"] =
                given["ApplicationEncryptionConfiguration"].clone();
        }
        let vpcs: Vec<Value> = list(&given["VpcConfigurations"])
            .iter()
            .map(|v| self.vpc(v))
            .collect::<Result<_, _>>()?;
        if !vpcs.is_empty() {
            out["VpcConfigurationDescriptions"] = json!(vpcs);
        }
        if sql {
            let mut record = json!({});
            let config = &given["SqlApplicationConfiguration"];
            for input in list(&config["Inputs"]) {
                self.add_input(&mut record, input)?;
            }
            for output in list(&config["Outputs"]) {
                self.add_output(&mut record, output)?;
            }
            for source in list(&config["ReferenceDataSources"]) {
                self.add_reference(&mut record, source)?;
            }
            out[SQL] = record;
        }
        Ok(out)
    }

    fn part_id(&self) -> String {
        format!("{}.{}", self.host.ids.alnum(1), self.host.ids.alnum(8))
    }

    fn vpc(&self, given: &Value) -> Result<Value, CloudError> {
        if list(&given["SubnetIds"]).is_empty() || list(&given["SecurityGroupIds"]).is_empty() {
            return Err(invalid(
                "A VPC configuration needs SubnetIds and SecurityGroupIds.",
            ));
        }
        Ok(json!({
            "VpcConfigurationId": self.part_id(), "VpcId": "vpc-00000000",
            "SubnetIds": given["SubnetIds"], "SecurityGroupIds": given["SecurityGroupIds"],
        }))
    }

    pub(crate) fn logging_option(&self, given: &Value) -> Result<Value, CloudError> {
        let arn = text(&given["LogStreamARN"]);
        if !arn.starts_with("arn:") || !arn.contains(":log-group:") || !arn.contains(":log-stream:")
        {
            return Err(invalid("LogStreamARN must name a log group and stream."));
        }
        Ok(json!({"CloudWatchLoggingOptionId": self.part_id(), "LogStreamARN": arn}))
    }

    fn add_input(&self, sql: &mut Value, input: &Value) -> Result<(), CloudError> {
        let prefix = text(&input["NamePrefix"]);
        if prefix.is_empty() || !input["InputSchema"].is_object() {
            return Err(invalid("An input needs NamePrefix and InputSchema."));
        }
        let parallelism = input["InputParallelism"]["Count"].as_u64().unwrap_or(1);
        let mut out = json!({
            "InputId": self.part_id(), "NamePrefix": prefix,
            "InAppStreamNames": (1..=parallelism.min(64))
                .map(|n| format!("{prefix}_{n:03}"))
                .collect::<Vec<_>>(),
            "InputSchema": input["InputSchema"],
            "InputParallelism": {"Count": parallelism},
        });
        for (from, to) in [
            ("KinesisStreamsInput", "KinesisStreamsInputDescription"),
            ("KinesisFirehoseInput", "KinesisFirehoseInputDescription"),
        ] {
            if !input[from].is_null() {
                out[to] = input[from].clone();
            }
        }
        if !input["InputProcessingConfiguration"].is_null() {
            out["InputProcessingConfigurationDescription"] =
                processing(&input["InputProcessingConfiguration"]);
        }
        push(sql, "InputDescriptions", out);
        Ok(())
    }

    fn add_output(&self, sql: &mut Value, output: &Value) -> Result<(), CloudError> {
        let name = text(&output["Name"]);
        if name.is_empty() || !output["DestinationSchema"].is_object() {
            return Err(invalid("An output needs Name and DestinationSchema."));
        }
        if list(&sql["OutputDescriptions"])
            .iter()
            .any(|o| o["Name"] == name)
        {
            return Err(invalid(format!("An output named {name} already exists.")));
        }
        let mut out = json!({"OutputId": self.part_id(), "Name": name,
                             "DestinationSchema": output["DestinationSchema"]});
        for (from, to) in [
            ("KinesisStreamsOutput", "KinesisStreamsOutputDescription"),
            ("KinesisFirehoseOutput", "KinesisFirehoseOutputDescription"),
            ("LambdaOutput", "LambdaOutputDescription"),
        ] {
            if !output[from].is_null() {
                out[to] = output[from].clone();
            }
        }
        push(sql, "OutputDescriptions", out);
        Ok(())
    }

    fn add_reference(&self, sql: &mut Value, source: &Value) -> Result<(), CloudError> {
        let table = text(&source["TableName"]);
        if table.is_empty() || !source["ReferenceSchema"].is_object() {
            return Err(invalid(
                "A reference data source needs TableName and ReferenceSchema.",
            ));
        }
        let out = json!({"ReferenceId": self.part_id(), "TableName": table,
            "ReferenceSchema": source["ReferenceSchema"],
            "S3ReferenceDataSourceDescription": source["S3ReferenceDataSource"]});
        push(sql, "ReferenceDataSourceDescriptions", out);
        Ok(())
    }

    /// The operations on the inputs, outputs and reference data of a SQL application.
    pub(crate) fn sql(&self, place: &Place, op: &str, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let mut app = self.current(place, body)?;
        if app["detail"]["RuntimeEnvironment"] != "SQL-1_0" {
            return Err(not_now("Only a SQL application has inputs and outputs."));
        }
        let previous = app["detail"].clone();
        let mut sql = app["detail"][CONFIG][SQL].clone();
        let member = match op {
            "AddApplicationInput" => {
                self.add_input(&mut sql, &body["Input"])?;
                "InputDescriptions"
            }
            "AddApplicationOutput" => {
                self.add_output(&mut sql, &body["Output"])?;
                "OutputDescriptions"
            }
            "AddApplicationReferenceDataSource" => {
                self.add_reference(&mut sql, &body["ReferenceDataSource"])?;
                "ReferenceDataSourceDescriptions"
            }
            "DeleteApplicationOutput" => {
                remove(
                    &mut sql,
                    "OutputDescriptions",
                    "OutputId",
                    &body["OutputId"],
                )?;
                "OutputDescriptions"
            }
            "DeleteApplicationReferenceDataSource" => {
                let id = &body["ReferenceId"];
                remove(
                    &mut sql,
                    "ReferenceDataSourceDescriptions",
                    "ReferenceId",
                    id,
                )?;
                "ReferenceDataSourceDescriptions"
            }
            _ => {
                let id = &body["InputId"];
                let mut inputs = list(&sql["InputDescriptions"]).to_vec();
                let input = inputs
                    .iter_mut()
                    .find(|i| i["InputId"] == *id)
                    .ok_or_else(|| missing("The input was not found."))?;
                if op == "AddApplicationInputProcessingConfiguration" {
                    input["InputProcessingConfigurationDescription"] =
                        processing(&body["InputProcessingConfiguration"]);
                } else if let Some(o) = input.as_object_mut() {
                    o.remove("InputProcessingConfigurationDescription");
                }
                sql["InputDescriptions"] = json!(inputs);
                "InputDescriptions"
            }
        };
        app["detail"][CONFIG][SQL] = sql;
        self.bump(&mut app, previous);
        self.save(place, &app)?;
        let detail = &app["detail"];
        let mut out = json!({"ApplicationARN": detail["ApplicationARN"],
                             "ApplicationVersionId": detail["ApplicationVersionId"]});
        match op {
            "AddApplicationInputProcessingConfiguration" => {
                out["InputId"] = body["InputId"].clone();
                let found = list(&detail[CONFIG][SQL][member])
                    .iter()
                    .find(|i| i["InputId"] == body["InputId"]);
                if let Some(i) = found {
                    out["InputProcessingConfigurationDescription"] =
                        i["InputProcessingConfigurationDescription"].clone();
                }
            }
            op if op.starts_with("Add") => out[member] = detail[CONFIG][SQL][member].clone(),
            _ => {}
        }
        Ok(out)
    }

    /// Logging options, VPC configurations and the maintenance window.
    pub(crate) fn setting(
        &self,
        place: &Place,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        if op == "UpdateApplicationMaintenanceConfiguration" {
            let mut app = self.app(place, text(&body["ApplicationName"]))?;
            let start = text(
                &body["ApplicationMaintenanceConfigurationUpdate"]
                    ["ApplicationMaintenanceWindowStartTimeUpdate"],
            );
            let window = start.split_once(':').and_then(|(h, m)| {
                let (h, m) = (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?);
                (h < 24 && m < 60).then(|| {
                    let end = format!("{:02}:{m:02}", (h + 8) % 24);
                    json!({"ApplicationMaintenanceWindowStartTime": start,
                           "ApplicationMaintenanceWindowEndTime": end})
                })
            });
            let window = window.ok_or_else(|| invalid("The start time must be HH:MM."))?;
            app["detail"]["ApplicationMaintenanceConfigurationDescription"] = window.clone();
            self.save(place, &app)?;
            return Ok(json!({"ApplicationARN": app["detail"]["ApplicationARN"],
                             "ApplicationMaintenanceConfigurationDescription": window}));
        }
        let mut app = self.current(place, body)?;
        let previous = app["detail"].clone();
        let mut added = Value::Null;
        match op {
            "AddApplicationCloudWatchLoggingOption" => {
                let option = self.logging_option(&body["CloudWatchLoggingOption"])?;
                push(
                    &mut app["detail"],
                    "CloudWatchLoggingOptionDescriptions",
                    option,
                );
            }
            "DeleteApplicationCloudWatchLoggingOption" => remove(
                &mut app["detail"],
                "CloudWatchLoggingOptionDescriptions",
                "CloudWatchLoggingOptionId",
                &body["CloudWatchLoggingOptionId"],
            )?,
            "AddApplicationVpcConfiguration" => {
                if !list(&app["detail"][CONFIG]["VpcConfigurationDescriptions"]).is_empty() {
                    return Err(not_now("The application already has a VPC configuration."));
                }
                added = self.vpc(&body["VpcConfiguration"])?;
                push(
                    &mut app["detail"][CONFIG],
                    "VpcConfigurationDescriptions",
                    added.clone(),
                );
            }
            _ => remove(
                &mut app["detail"][CONFIG],
                "VpcConfigurationDescriptions",
                "VpcConfigurationId",
                &body["VpcConfigurationId"],
            )?,
        }
        self.bump(&mut app, previous);
        let kind = op.replace("Application", "");
        let operation = self.operation(&mut app, &kind);
        self.save(place, &app)?;
        let detail = &app["detail"];
        let mut out = json!({"ApplicationARN": detail["ApplicationARN"],
            "ApplicationVersionId": detail["ApplicationVersionId"], "OperationId": operation});
        match op {
            "AddApplicationCloudWatchLoggingOption"
            | "DeleteApplicationCloudWatchLoggingOption" => {
                out["CloudWatchLoggingOptionDescriptions"] =
                    json!(list(&detail["CloudWatchLoggingOptionDescriptions"]));
            }
            "AddApplicationVpcConfiguration" => out["VpcConfigurationDescription"] = added,
            _ => {}
        }
        Ok(out)
    }

    pub(crate) async fn update(
        self: &std::sync::Arc<Self>,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let place = Place::of(ctx);
        let app = self.current(&place, body)?;
        let mut detail = app["detail"].clone();
        let name = text(&detail["ApplicationName"]).to_string();
        let status = text(&detail["ApplicationStatus"]).to_string();
        if !["READY", "RUNNING"].contains(&status.as_str()) {
            return Err(crate::in_use(format!("The application is {status}.")));
        }
        let previous = detail.clone();
        if let Some(role) = body["ServiceExecutionRoleUpdate"].as_str() {
            mcle_cloud_aws::targets::pass_role(
                &self.host,
                ctx,
                role,
                "kinesisanalytics.amazonaws.com",
            )
            .await?;
            detail["ServiceExecutionRole"] = json!(role);
        }
        if let Some(runtime) = body["RuntimeEnvironmentUpdate"].as_str() {
            check_runtime(runtime)?;
            if runtime.starts_with("FLINK")
                != text(&detail["RuntimeEnvironment"]).starts_with("FLINK")
            {
                return Err(invalid(
                    "The runtime can only change between Flink versions.",
                ));
            }
            detail["RuntimeEnvironment"] = json!(runtime);
        }
        let updates = &body["ApplicationConfigurationUpdate"];
        for unsupported in [
            "SqlApplicationConfigurationUpdate",
            "ZeppelinApplicationConfigurationUpdate",
        ] {
            if !updates[unsupported].is_null() {
                return Err(invalid(format!("MCLE does not apply {unsupported}.")));
            }
        }
        let code = &updates["ApplicationCodeConfigurationUpdate"];
        if !code.is_null() {
            let old = &detail[CONFIG]["ApplicationCodeConfigurationDescription"];
            let kind = code["CodeContentTypeUpdate"]
                .as_str()
                .unwrap_or_else(|| text(&old["CodeContentType"]));
            let update = &code["CodeContentUpdate"];
            let at = &update["S3ContentLocationUpdate"];
            let was = &old["CodeContentDescription"]["S3ApplicationCodeLocationDescription"];
            let mut content = json!({});
            if let Some(t) = update["TextContentUpdate"].as_str() {
                content["TextContent"] = json!(t);
            } else if let Some(z) = update["ZipFileContentUpdate"].as_str() {
                content["ZipFileContent"] = json!(z);
            } else if at.is_object() || was.is_object() {
                let pick = |new: &str, key: &str| match at[new].is_null() {
                    true => was[key].clone(),
                    false => at[new].clone(),
                };
                content["S3ContentLocation"] = json!({
                    "BucketARN": pick("BucketARNUpdate", "BucketARN"),
                    "FileKey": pick("FileKeyUpdate", "FileKey"),
                });
                if !at["ObjectVersionUpdate"].is_null() {
                    content["S3ContentLocation"]["ObjectVersion"] =
                        at["ObjectVersionUpdate"].clone();
                }
            } else if let Some(t) = old["CodeContentDescription"]["TextContent"].as_str() {
                content["TextContent"] = json!(t);
            }
            let given = json!({"CodeContentType": kind, "CodeContent": content});
            let role = text(&detail["ServiceExecutionRole"]).to_string();
            detail[CONFIG]["ApplicationCodeConfigurationDescription"] =
                self.code(&place, &name, &role, &given).await?;
        }
        let flink = &updates["FlinkApplicationConfigurationUpdate"];
        if !flink.is_null() {
            let old = &detail[CONFIG]["FlinkApplicationConfigurationDescription"];
            if old.is_null() {
                return Err(invalid("The application has no Flink configuration."));
            }
            let mut given = json!({});
            for part in [
                "CheckpointConfiguration",
                "MonitoringConfiguration",
                "ParallelismConfiguration",
            ] {
                let mut now = old[format!("{part}Description")].clone();
                if let Some(o) = now.as_object_mut() {
                    o.remove("CurrentParallelism");
                }
                for (k, v) in flink[format!("{part}Update")]
                    .as_object()
                    .into_iter()
                    .flatten()
                {
                    now[k.trim_end_matches("Update")] = v.clone();
                }
                given[part] = now;
            }
            detail[CONFIG]["FlinkApplicationConfigurationDescription"] =
                flink_configuration(&given)?;
        }
        if !updates["EnvironmentPropertyUpdates"].is_null() {
            detail[CONFIG]["EnvironmentPropertyDescriptions"] =
                property_groups(&updates["EnvironmentPropertyUpdates"])?;
        }
        if let Some(v) =
            updates["ApplicationSnapshotConfigurationUpdate"]["SnapshotsEnabledUpdate"].as_bool()
        {
            detail[CONFIG]["ApplicationSnapshotConfigurationDescription"] =
                json!({ "SnapshotsEnabled": v });
        }
        if let Some(v) = updates["ApplicationSystemRollbackConfigurationUpdate"]
            ["RollbackEnabledUpdate"]
            .as_bool()
        {
            detail[CONFIG]["ApplicationSystemRollbackConfigurationDescription"] =
                json!({ "RollbackEnabled": v });
        }
        let encryption = &updates["ApplicationEncryptionConfigurationUpdate"];
        if !encryption.is_null() {
            let mut now = json!({});
            for (k, v) in encryption.as_object().into_iter().flatten() {
                now[k.trim_end_matches("Update")] = v.clone();
            }
            detail[CONFIG]["ApplicationEncryptionConfigurationDescription"] = now;
        }
        if !list(&updates["VpcConfigurationUpdates"]).is_empty() {
            let mut vpcs = list(&detail[CONFIG]["VpcConfigurationDescriptions"]).to_vec();
            for change in list(&updates["VpcConfigurationUpdates"]) {
                let vpc = vpcs
                    .iter_mut()
                    .find(|v| v["VpcConfigurationId"] == change["VpcConfigurationId"])
                    .ok_or_else(|| missing("The VPC configuration was not found."))?;
                for key in ["SubnetIds", "SecurityGroupIds"] {
                    let new = &change[format!("{}Updates", key.trim_end_matches('s'))];
                    if !new.is_null() {
                        vpc[key] = new.clone();
                    }
                }
            }
            detail[CONFIG]["VpcConfigurationDescriptions"] = json!(vpcs);
        }
        for change in list(&body["CloudWatchLoggingOptionUpdates"]) {
            let mut options = list(&detail["CloudWatchLoggingOptionDescriptions"]).to_vec();
            let option = options
                .iter_mut()
                .find(|o| o["CloudWatchLoggingOptionId"] == change["CloudWatchLoggingOptionId"])
                .ok_or_else(|| missing("The logging option was not found."))?;
            if let Some(arn) = change["LogStreamARNUpdate"].as_str() {
                option["LogStreamARN"] = json!(arn);
            }
            detail["CloudWatchLoggingOptionDescriptions"] = json!(options);
        }
        let run = &body["RunConfigurationUpdate"];
        if !run.is_null() {
            detail[CONFIG]["RunConfigurationDescription"] = crate::run::run_configuration(run)?;
        }
        // Another change may have been made while the code was read.
        let operation;
        let app = {
            let _guard = self.lock();
            let mut app = self.current(&place, body)?;
            app["detail"] = detail;
            self.bump(&mut app, previous);
            operation = self.operation(&mut app, "UpdateApplication");
            self.save(&place, &app)?;
            app
        };
        if status == "RUNNING" {
            self.restart(&place, &name).await;
        }
        let app = self.app(&place, &name).unwrap_or(app);
        Ok(json!({"ApplicationDetail": app["detail"], "OperationId": operation}))
    }
}

fn processing(given: &Value) -> Value {
    json!({"InputLambdaProcessorDescription": given["InputLambdaProcessor"]})
}

fn push(at: &mut Value, member: &str, item: Value) {
    let mut all = list(&at[member]).to_vec();
    all.push(item);
    at[member] = json!(all);
}

fn remove(at: &mut Value, member: &str, key: &str, id: &Value) -> Result<(), CloudError> {
    let mut all = list(&at[member]).to_vec();
    let before = all.len();
    all.retain(|i| i[key] != *id);
    if all.len() == before {
        return Err(missing(format!("{key} {} was not found.", text(id))));
    }
    at[member] = json!(all);
    Ok(())
}
