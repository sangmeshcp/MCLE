//! The configuration recorder, the delivery channel and the retention configuration, each at
//! most one to an account and region.

use crate::{bad_value, error, invalid, location, tags_of, text, Config, Record};
use mcle_cloud_aws::targets::{self, Call};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

fn no_recorder(name: &str) -> CloudError {
    error(
        "NoSuchConfigurationRecorderException",
        format!("Cannot find configuration recorder with the specified name '{name}'."),
    )
}

fn no_channel(name: &str) -> CloudError {
    error(
        "NoSuchDeliveryChannelException",
        format!("Cannot find delivery channel with specified name '{name}'."),
    )
}

/// The recording group as it is reported, with its strategy worked out.
fn recording_group(g: &Value) -> Result<Value, CloudError> {
    let bad = |m: &str| error("InvalidRecordingGroupException", m);
    if g.is_null() {
        return Ok(json!({
            "allSupported": true, "includeGlobalResourceTypes": false, "resourceTypes": [],
            "exclusionByResourceTypes": {"resourceTypes": []},
            "recordingStrategy": {"useOnly": "ALL_SUPPORTED_RESOURCE_TYPES"},
        }));
    }
    let types = g["resourceTypes"].as_array().cloned().unwrap_or_default();
    let excluded = g["exclusionByResourceTypes"]["resourceTypes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let all = g["allSupported"] == true;
    let global = g["includeGlobalResourceTypes"] == true;
    let asked = g["recordingStrategy"]["useOnly"].as_str();
    let strategy = match (all, types.is_empty(), excluded.is_empty()) {
        (true, true, true) => "ALL_SUPPORTED_RESOURCE_TYPES",
        (false, false, true) => "INCLUSION_BY_RESOURCE_TYPES",
        (false, true, false) => "EXCLUSION_BY_RESOURCE_TYPES",
        _ => {
            return Err(bad(
                "set allSupported, or list resource types to include or to exclude",
            ))
        }
    };
    if global && !all {
        return Err(bad("includeGlobalResourceTypes requires allSupported"));
    }
    if asked.is_some_and(|a| a != strategy) {
        return Err(bad("recordingStrategy does not match the other fields"));
    }
    Ok(json!({
        "allSupported": all, "includeGlobalResourceTypes": global, "resourceTypes": types,
        "exclusionByResourceTypes": {"resourceTypes": excluded},
        "recordingStrategy": {"useOnly": strategy},
    }))
}

impl Config {
    fn recorder(&self, ctx: &RequestContext) -> Option<(String, Record)> {
        self.all(ctx, "recorder").into_iter().next()
    }

    pub(crate) fn require_recorder(
        &self,
        ctx: &RequestContext,
    ) -> Result<(String, Record), CloudError> {
        self.recorder(ctx).ok_or_else(|| {
            error(
                "NoAvailableConfigurationRecorderException",
                "Configuration recorder is not available to put a delivery channel or rule.",
            )
        })
    }

    pub(crate) async fn put_recorder(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let r = &b["ConfigurationRecorder"];
        let name = r["name"].as_str().unwrap_or("default");
        if name.is_empty() || name.len() > 256 {
            return Err(error(
                "InvalidConfigurationRecorderNameException",
                "a recorder name is 1 to 256 characters",
            ));
        }
        let role = text(&r["roleARN"]);
        if role.is_empty() {
            return Err(error("InvalidRoleException", "roleARN is required"));
        }
        for member in ["connectorArn", "scopeConfiguration", "servicePrincipal"] {
            if !r[member].is_null() {
                return Err(invalid(format!("MCLE supports no recorder {member}")));
            }
        }
        let group = recording_group(&r["recordingGroup"])?;
        let mode = match &r["recordingMode"] {
            Value::Null => json!({"recordingFrequency": "CONTINUOUS"}),
            m if ["CONTINUOUS", "DAILY"].contains(&text(&m["recordingFrequency"])) => m.clone(),
            _ => return Err(invalid("recordingFrequency is CONTINUOUS or DAILY")),
        };
        targets::pass_role(&self.host, ctx, role, "config.amazonaws.com").await?;
        let tags = tags_of(&b["Tags"])?;

        let _guard = self.lock();
        let (account, region) = location(ctx);
        let existing = self.recorder(ctx);
        let mut record = match existing {
            Some((n, record)) if n == name => record,
            Some(_) => {
                return Err(error(
                    "MaxNumberOfConfigurationRecordersExceededException",
                    "an account has one configuration recorder in a region",
                ))
            }
            None => {
                let id = self.host.ids.alnum(16).to_lowercase();
                Record {
                    view: json!({"arn": format!(
                        "arn:aws:config:{region}:{account}:configuration-recorder/{name}/{id}")}),
                    tags,
                    extra: json!({"recording": false}),
                }
            }
        };
        let view = json!({
            "arn": record.view["arn"], "name": name, "roleARN": role,
            "recordingGroup": group, "recordingMode": mode,
        });
        record.view = view;
        self.put(ctx, "recorder", name, &record)?;
        Ok(json!({}))
    }

    fn recorders_named(&self, ctx: &RequestContext, b: &Value) -> Result<Vec<Record>, CloudError> {
        let all = self.all(ctx, "recorder");
        let names = b["ConfigurationRecorderNames"].as_array();
        for n in names.into_iter().flatten() {
            if !all.iter().any(|(have, _)| have == text(n)) {
                return Err(no_recorder(text(n)));
            }
        }
        Ok(all
            .into_iter()
            .map(|(_, r)| r)
            .filter(|r| b["Arn"].is_null() || r.view["arn"] == b["Arn"])
            .collect())
    }

    pub(crate) fn describe_recorders(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let list: Vec<Value> = self
            .recorders_named(ctx, b)?
            .into_iter()
            .map(|r| r.view)
            .collect();
        Ok(json!({ "ConfigurationRecorders": list }))
    }

    pub(crate) fn recorder_status(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let list: Vec<Value> = self
            .recorders_named(ctx, b)?
            .into_iter()
            .map(|r| {
                let mut s = r.extra.clone();
                s["arn"] = r.view["arn"].clone();
                s["name"] = r.view["name"].clone();
                // Nothing is ever recorded, so a recording stays pending.
                s["lastStatus"] = json!("Pending");
                s
            })
            .collect();
        Ok(json!({ "ConfigurationRecordersStatus": list }))
    }

    pub(crate) fn set_recording(
        &self,
        ctx: &RequestContext,
        b: &Value,
        on: bool,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let name = text(&b["ConfigurationRecorderName"]);
        let mut r = self
            .get(ctx, "recorder", name)
            .ok_or_else(|| no_recorder(name))?;
        if on && self.all(ctx, "channel").is_empty() {
            return Err(error(
                "NoAvailableDeliveryChannelException",
                "Delivery channel is not available to start configuration recorder.",
            ));
        }
        r.extra["recording"] = json!(on);
        let now = self.now();
        r.extra[if on { "lastStartTime" } else { "lastStopTime" }] = json!(now);
        r.extra["lastStatusChangeTime"] = json!(now);
        self.put(ctx, "recorder", name, &r)?;
        Ok(json!({}))
    }

    pub(crate) fn delete_recorder(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let name = text(&b["ConfigurationRecorderName"]);
        self.delete(ctx, "recorder", name)
            .ok_or_else(|| no_recorder(name))?;
        Ok(json!({}))
    }

    pub(crate) async fn put_channel(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let c = &b["DeliveryChannel"];
        let name = c["name"].as_str().unwrap_or("default");
        if name.is_empty() || name.len() > 256 {
            return Err(error(
                "InvalidDeliveryChannelNameException",
                "a channel name is 1 to 256 characters",
            ));
        }
        self.require_recorder(ctx)?;
        let (account, region) = location(ctx);
        let arn = format!("arn:aws:config:{region}:{account}:delivery-channel/{name}");
        let bucket = text(&c["s3BucketName"]);
        let mut head = Call::new("s3", "HeadBucket", Value::Null);
        head.path.push(("Bucket".into(), bucket.into()));
        if bucket.is_empty() || self.call(ctx, &arn, head).await.is_err() {
            return Err(error(
                "NoSuchBucketException",
                format!("Cannot find the S3 bucket '{bucket}'."),
            ));
        }
        if let Some(topic) = c["snsTopicARN"].as_str() {
            let call = Call::new("sns", "GetTopicAttributes", json!({ "TopicArn": topic }));
            if !topic.starts_with("arn:aws:sns:") || self.call(ctx, topic, call).await.is_err() {
                return Err(error(
                    "InvalidSNSTopicARNException",
                    format!("the SNS topic {topic} does not exist"),
                ));
            }
        }
        if c["s3KmsKeyArn"]
            .as_str()
            .is_some_and(|k| !k.starts_with("arn:aws:kms:"))
        {
            return Err(error("InvalidS3KmsKeyArnException", "not a KMS key ARN"));
        }
        if let Some(f) = c["configSnapshotDeliveryProperties"]["deliveryFrequency"].as_str() {
            crate::rules::frequency(f)?;
        }
        let _guard = self.lock();
        if self.all(ctx, "channel").iter().any(|(n, _)| n != name) {
            return Err(error(
                "MaxNumberOfDeliveryChannelsExceededException",
                "an account has one delivery channel in a region",
            ));
        }
        let mut view = c.clone();
        view["name"] = json!(name);
        let record = Record {
            view,
            ..Record::default()
        };
        self.put(ctx, "channel", name, &record)?;
        Ok(json!({}))
    }

    pub(crate) fn describe_channels(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let all = self.all(ctx, "channel");
        for n in b["DeliveryChannelNames"].as_array().into_iter().flatten() {
            if !all.iter().any(|(have, _)| have == text(n)) {
                return Err(no_channel(text(n)));
            }
        }
        let list: Vec<Value> = all.into_iter().map(|(_, r)| r.view).collect();
        Ok(json!({ "DeliveryChannels": list }))
    }

    pub(crate) fn delete_channel(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let name = text(&b["DeliveryChannelName"]);
        if self.get(ctx, "channel", name).is_none() {
            return Err(no_channel(name));
        }
        if self
            .recorder(ctx)
            .is_some_and(|(_, r)| r.extra["recording"] == true)
        {
            return Err(error(
                "LastDeliveryChannelDeleteFailedException",
                "Failed to delete last specified delivery channel, because there is a running \
                 configuration recorder.",
            ));
        }
        self.delete(ctx, "channel", name);
        Ok(json!({}))
    }

    pub(crate) fn put_retention(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let days = b["RetentionPeriodInDays"]
            .as_u64()
            .filter(|d| (30..=2557).contains(d))
            .ok_or_else(|| bad_value("RetentionPeriodInDays must be between 30 and 2557"))?;
        let view = json!({"Name": "default", "RetentionPeriodInDays": days});
        let record = Record {
            view: view.clone(),
            ..Record::default()
        };
        let _guard = self.lock();
        self.put(ctx, "retention", "default", &record)?;
        Ok(json!({ "RetentionConfiguration": view }))
    }

    pub(crate) fn describe_retention(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let all = self.all(ctx, "retention");
        for n in b["RetentionConfigurationNames"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if !all.iter().any(|(have, _)| have == text(n)) {
                return Err(error(
                    "NoSuchRetentionConfigurationException",
                    format!("no retention configuration {}", text(n)),
                ));
            }
        }
        let list: Vec<Value> = all.into_iter().map(|(_, r)| r.view).collect();
        Ok(json!({ "RetentionConfigurations": list }))
    }

    pub(crate) fn delete_retention(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let name = text(&b["RetentionConfigurationName"]);
        self.delete(ctx, "retention", name).ok_or_else(|| {
            error(
                "NoSuchRetentionConfigurationException",
                format!("no retention configuration {name}"),
            )
        })?;
        Ok(json!({}))
    }
}
