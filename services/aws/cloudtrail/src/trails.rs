//! Trails. A multi-region trail is seen from every region and changed only from its home.

use crate::{error, invalid, location, selectors, tags_of, CloudTrail, Tags};
use mcle_cloud_aws::targets::{self, Call};
use mcle_sdk::{CloudError, RequestContext};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const MAX_TRAILS: usize = 5;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Trail {
    pub name: String,
    pub arn: String,
    pub home: String,
    bucket: String,
    prefix: String,
    sns: String,
    sns_arn: String,
    global: bool,
    multi_region: bool,
    validation: bool,
    log_group: String,
    log_role: String,
    kms: String,
    /// `None` while the trail has its default selectors.
    basic: Option<Value>,
    advanced: Option<Value>,
    insights: Vec<Value>,
    logging: bool,
    started: Option<f64>,
    stopped: Option<f64>,
    pub tags: Tags,
}

fn valid_name(name: &str) -> Result<(), CloudError> {
    let punct = |c: u8| b"._-".contains(&c);
    let b = name.as_bytes();
    let ok = (3..=128).contains(&b.len())
        && b.iter().all(|&c| c.is_ascii_alphanumeric() || punct(c))
        && !punct(b[0])
        && !punct(b[b.len() - 1])
        && !b.windows(2).any(|w| punct(w[0]) && punct(w[1]))
        && name.parse::<std::net::Ipv4Addr>().is_err();
    match ok {
        true => Ok(()),
        false => Err(error(
            "InvalidTrailNameException",
            format!("{name:?} is not a valid trail name"),
        )),
    }
}

fn missing(name: &str) -> CloudError {
    error("TrailNotFoundException", format!("Unknown trail: {name}"))
}

fn view(t: &Trail) -> Value {
    let mut v = json!({
        "Name": t.name, "TrailARN": t.arn, "HomeRegion": t.home, "S3BucketName": t.bucket,
        "IncludeGlobalServiceEvents": t.global, "IsMultiRegionTrail": t.multi_region,
        "LogFileValidationEnabled": t.validation, "IsOrganizationTrail": false,
        "HasCustomEventSelectors": t.basic.is_some() || t.advanced.is_some(),
        "HasInsightSelectors": !t.insights.is_empty(),
    });
    for (k, s) in [
        ("S3KeyPrefix", &t.prefix),
        ("SnsTopicName", &t.sns),
        ("SnsTopicARN", &t.sns_arn),
        ("CloudWatchLogsLogGroupArn", &t.log_group),
        ("CloudWatchLogsRoleArn", &t.log_role),
        ("KmsKeyId", &t.kms),
    ] {
        if !s.is_empty() {
            v[k] = json!(s);
        }
    }
    v
}

impl CloudTrail {
    /// The trail a name or ARN refers to, as seen from the request's region.
    fn trail(&self, ctx: &RequestContext, name: &str) -> Result<(String, Trail), CloudError> {
        let (account, region) = location(ctx);
        let found = if let Some(rest) = name.strip_prefix("arn:") {
            let p: Vec<&str> = rest.splitn(5, ':').collect();
            let &["aws", "cloudtrail", home, owner, resource] = p.as_slice() else {
                return Err(error(
                    "CloudTrailARNInvalidException",
                    format!("{name} is not a trail ARN"),
                ));
            };
            let trail = resource.strip_prefix("trail/").unwrap_or_default();
            let key = format!("{account}/{home}/{trail}");
            self.trails
                .get(&ctx.sandbox, &key)
                .filter(|t| owner == account && (home == region || t.multi_region))
                .map(|t| (key, t))
        } else {
            valid_name(name)?;
            let here = format!("{account}/{region}/{name}");
            match self.trails.get(&ctx.sandbox, &here) {
                Some(t) => Some((here, t)),
                None => self
                    .trails
                    .list(&ctx.sandbox, &format!("{account}/"))
                    .into_iter()
                    .find(|(_, t)| t.multi_region && t.name == name),
            }
        };
        found.ok_or_else(|| missing(name))
    }

    /// As [`Self::trail`], for a change, which only the home region accepts.
    pub(crate) fn home_trail(
        &self,
        ctx: &RequestContext,
        name: &Value,
    ) -> Result<(String, Trail), CloudError> {
        let (key, t) = self.trail(ctx, name.as_str().unwrap_or_default())?;
        if t.home != location(ctx).1 {
            return Err(error(
                "InvalidHomeRegionException",
                format!("This operation must be called from {}", t.home),
            ));
        }
        Ok((key, t))
    }

    /// Applies the settings `b` carries and checks that what they name exists.
    async fn apply(
        &self,
        ctx: &RequestContext,
        t: &mut Trail,
        b: &Value,
    ) -> Result<(), CloudError> {
        let (account, region) = location(ctx);
        if b["IsOrganizationTrail"] == true {
            return Err(error(
                "UnsupportedOperationException",
                "MCLE does not model organization trails",
            ));
        }
        if b["RecursiveLogging"] == true {
            return Err(invalid(
                "MCLE records no events, so RecursiveLogging has no meaning",
            ));
        }
        for (member, field) in [
            ("IncludeGlobalServiceEvents", &mut t.global),
            ("IsMultiRegionTrail", &mut t.multi_region),
            ("EnableLogFileValidation", &mut t.validation),
        ] {
            if let Some(v) = b[member].as_bool() {
                *field = v;
            }
        }
        if t.multi_region && !t.global {
            return Err(error(
                "InvalidParameterCombinationException",
                "Multi-Region trail must include global service events.",
            ));
        }
        if let Some(bucket) = b["S3BucketName"].as_str() {
            let shaped = (3..=63).contains(&bucket.len())
                && bucket
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b".-".contains(&c));
            if !shaped {
                return Err(error(
                    "InvalidS3BucketNameException",
                    format!("{bucket:?} is not a valid bucket name"),
                ));
            }
            let mut head = Call::new("s3", "HeadBucket", Value::Null);
            head.path.push(("Bucket".into(), bucket.into()));
            self.read(ctx, &t.arn, head).await.map_err(|_| {
                error(
                    "S3BucketDoesNotExistException",
                    format!("S3 bucket does not exist: {bucket}"),
                )
            })?;
            t.bucket = bucket.into();
        }
        if let Some(prefix) = b["S3KeyPrefix"].as_str() {
            if prefix.len() > 200 {
                return Err(error(
                    "InvalidS3PrefixException",
                    "S3KeyPrefix is at most 200 characters",
                ));
            }
            t.prefix = prefix.into();
        }
        if let Some(topic) = b["SnsTopicName"].as_str() {
            let arn = match topic {
                "" => String::new(),
                a if a.starts_with("arn:") => a.into(),
                name => format!("arn:aws:sns:{region}:{account}:{name}"),
            };
            if !arn.is_empty() {
                let call = Call::new("sns", "GetTopicAttributes", json!({"TopicArn": arn}));
                self.read(ctx, &arn, call).await.map_err(|_| {
                    error(
                        "InsufficientSnsTopicPolicyException",
                        format!("SNS topic {topic} does not exist"),
                    )
                })?;
            }
            t.sns = topic.rsplit(':').next().unwrap_or_default().into();
            t.sns_arn = arn;
        }
        if let Some(group) = b["CloudWatchLogsLogGroupArn"].as_str() {
            t.log_group = group.into();
        }
        if let Some(role) = b["CloudWatchLogsRoleArn"].as_str() {
            t.log_role = role.into();
        }
        if t.log_group.is_empty() != t.log_role.is_empty() {
            return Err(error(
                "InvalidCloudWatchLogsLogGroupArnException",
                "CloudWatchLogsLogGroupArn and CloudWatchLogsRoleArn go together",
            ));
        }
        let changed =
            b["CloudWatchLogsLogGroupArn"].is_string() || b["CloudWatchLogsRoleArn"].is_string();
        if changed && !t.log_group.is_empty() {
            self.check_log_group(ctx, &t.log_group).await?;
            targets::pass_role(&self.host, ctx, &t.log_role, "cloudtrail.amazonaws.com").await?;
        }
        if let Some(key) = b["KmsKeyId"].as_str() {
            t.kms = match key {
                "" => String::new(),
                key => {
                    let call = Call::new("kms", "DescribeKey", json!({ "KeyId": key }));
                    let out = self.read(ctx, &t.arn, call).await.map_err(|_| {
                        error(
                            "KmsKeyNotFoundException",
                            format!("KMS key {key} not found"),
                        )
                    })?;
                    targets::response_json(&out)["KeyMetadata"]["Arn"]
                        .as_str()
                        .unwrap_or(key)
                        .into()
                }
            };
        }
        Ok(())
    }

    async fn check_log_group(&self, ctx: &RequestContext, arn: &str) -> Result<(), CloudError> {
        let bad = || {
            error(
                "InvalidCloudWatchLogsLogGroupArnException",
                format!("{arn} is not the ARN of a log group"),
            )
        };
        let name = arn
            .strip_prefix("arn:aws:logs:")
            .and_then(|r| r.split_once(":log-group:"))
            .map(|(_, n)| n.trim_end_matches(":*"))
            .filter(|n| !n.is_empty())
            .ok_or_else(bad)?;
        let call = Call::new(
            "logs",
            "DescribeLogGroups",
            json!({ "logGroupNamePrefix": name }),
        );
        let out = self.read(ctx, arn, call).await?;
        targets::response_json(&out)["logGroups"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|g| g["logGroupName"] == name)
            .then_some(())
            .ok_or_else(bad)
    }

    pub(crate) async fn create_trail(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = b["Name"].as_str().unwrap_or_default();
        valid_name(name)?;
        let (account, region) = location(ctx);
        let mut t = Trail {
            name: name.into(),
            arn: format!("arn:aws:cloudtrail:{region}:{account}:trail/{name}"),
            home: region.clone(),
            global: true,
            tags: tags_of(&b["TagsList"])?,
            ..Trail::default()
        };
        if b["S3BucketName"].as_str().unwrap_or_default().is_empty() {
            return Err(error(
                "InvalidS3BucketNameException",
                "S3BucketName is required",
            ));
        }
        self.apply(ctx, &mut t, b).await?;
        let _guard = self.lock();
        let key = format!("{account}/{region}/{name}");
        if self.trails.get(&ctx.sandbox, &key).is_some() {
            return Err(error(
                "TrailAlreadyExistsException",
                format!("Trail {name} already exists for customer: {account}"),
            ));
        }
        let here = self
            .trails
            .list(&ctx.sandbox, &format!("{account}/{region}/"));
        if here.len() >= MAX_TRAILS {
            return Err(error(
                "MaximumNumberOfTrailsExceededException",
                format!("{account} already has {MAX_TRAILS} trails in {region}"),
            ));
        }
        self.trails.put(&ctx.sandbox, &key, &t)?;
        Ok(change_view(&t))
    }

    pub(crate) async fn update_trail(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (key, mut t) = self.home_trail(ctx, &b["Name"])?;
        self.apply(ctx, &mut t, b).await?;
        let _guard = self.lock();
        if let Some(current) = self.trails.get(&ctx.sandbox, &key) {
            t.tags = current.tags;
            t.logging = current.logging;
            t.started = current.started;
            t.stopped = current.stopped;
        } else {
            return Err(missing(&t.name));
        }
        self.trails.put(&ctx.sandbox, &key, &t)?;
        Ok(change_view(&t))
    }

    pub(crate) fn get_trail(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let (_, t) = self.trail(ctx, b["Name"].as_str().unwrap_or_default())?;
        Ok(json!({ "Trail": view(&t) }))
    }

    pub(crate) fn delete_trail(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, _) = self.home_trail(ctx, &b["Name"])?;
        self.trails.delete(&ctx.sandbox, &key);
        Ok(json!({}))
    }

    /// The trails of the account that the request's region sees.
    fn visible(&self, ctx: &RequestContext, shadows: bool) -> Vec<Trail> {
        let (account, region) = location(ctx);
        self.trails
            .list(&ctx.sandbox, &format!("{account}/"))
            .into_iter()
            .map(|(_, t)| t)
            .filter(|t| t.home == region || shadows && t.multi_region)
            .collect()
    }

    pub(crate) fn describe_trails(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let shadows = b["includeShadowTrails"].as_bool().unwrap_or(true);
        let names: Vec<&str> = b["trailNameList"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let mut all = self.visible(ctx, shadows);
        if !names.is_empty() {
            for n in &names {
                if !n.starts_with("arn:") {
                    valid_name(n)?;
                }
            }
            all.retain(|t| names.contains(&t.name.as_str()) || names.contains(&t.arn.as_str()));
        }
        Ok(json!({ "trailList": all.iter().map(view).collect::<Vec<_>>() }))
    }

    pub(crate) fn list_trails(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let after = b["NextToken"].as_str().unwrap_or_default();
        let mut all = self.visible(ctx, true);
        all.sort_by(|a, z| a.arn.cmp(&z.arn));
        let mut rest = all.into_iter().filter(|t| t.arn.as_str() > after);
        let page: Vec<Trail> = rest.by_ref().take(100).collect();
        let mut out = json!({"Trails": page.iter()
            .map(|t| json!({"TrailARN": t.arn, "Name": t.name, "HomeRegion": t.home}))
            .collect::<Vec<_>>()});
        if rest.next().is_some() {
            out["NextToken"] = json!(page.last().map(|t| t.arn.clone()));
        }
        Ok(out)
    }

    pub(crate) fn trail_status(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (_, t) = self.trail(ctx, b["Name"].as_str().unwrap_or_default())?;
        let mut out = json!({ "IsLogging": t.logging });
        if let Some(at) = t.started {
            out["StartLoggingTime"] = json!(at);
        }
        if let Some(at) = t.stopped {
            out["StopLoggingTime"] = json!(at);
        }
        Ok(out)
    }

    pub(crate) fn set_logging(
        &self,
        ctx: &RequestContext,
        b: &Value,
        on: bool,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut t) = self.home_trail(ctx, &b["Name"])?;
        t.logging = on;
        match on {
            true => t.started = Some(self.now()),
            false => t.stopped = Some(self.now()),
        }
        self.trails.put(&ctx.sandbox, &key, &t)?;
        Ok(json!({}))
    }

    pub(crate) fn put_event_selectors(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut t) = self.home_trail(ctx, &b["TrailName"])?;
        match (&b["EventSelectors"], &b["AdvancedEventSelectors"]) {
            (basic, Value::Null) if !basic.is_null() => {
                let basic = selectors::basic(basic)?;
                t.basic = (basic != selectors::default_basic()).then_some(basic);
                t.advanced = None;
            }
            (Value::Null, advanced) if !advanced.is_null() => {
                t.advanced = Some(selectors::advanced(advanced)?);
                t.basic = None;
            }
            _ => {
                return Err(error(
                    "InvalidParameterCombinationException",
                    "give either EventSelectors or AdvancedEventSelectors",
                ))
            }
        }
        self.trails.put(&ctx.sandbox, &key, &t)?;
        Ok(selector_view(&t))
    }

    pub(crate) fn get_event_selectors(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (_, t) = self.trail(ctx, b["TrailName"].as_str().unwrap_or_default())?;
        Ok(selector_view(&t))
    }

    pub(crate) fn put_insight_selectors(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        if !b["EventDataStore"].is_null() || !b["InsightsDestination"].is_null() {
            return Err(error(
                "UnsupportedOperationException",
                "MCLE supports Insights selectors on trails only",
            ));
        }
        let selectors = selectors::insights(&b["InsightSelectors"])?;
        let _guard = self.lock();
        let (key, mut t) = self.home_trail(ctx, &b["TrailName"])?;
        t.insights = selectors.as_array().cloned().unwrap_or_default();
        self.trails.put(&ctx.sandbox, &key, &t)?;
        Ok(json!({"TrailARN": t.arn, "InsightSelectors": t.insights}))
    }

    pub(crate) fn get_insight_selectors(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        if !b["EventDataStore"].is_null() {
            return Err(error(
                "UnsupportedOperationException",
                "MCLE supports Insights selectors on trails only",
            ));
        }
        let (_, t) = self.trail(ctx, b["TrailName"].as_str().unwrap_or_default())?;
        if t.insights.is_empty() {
            return Err(error(
                "InsightNotEnabledException",
                format!("Trail {} does not have insights enabled", t.arn),
            ));
        }
        Ok(json!({"TrailARN": t.arn, "InsightSelectors": t.insights}))
    }
}

/// What CreateTrail and UpdateTrail answer with.
fn change_view(t: &Trail) -> Value {
    let mut v = view(t);
    if let Some(o) = v.as_object_mut() {
        for k in [
            "HomeRegion",
            "HasCustomEventSelectors",
            "HasInsightSelectors",
        ] {
            o.remove(k);
        }
    }
    v
}

fn selector_view(t: &Trail) -> Value {
    match &t.advanced {
        Some(a) => json!({"TrailARN": t.arn, "AdvancedEventSelectors": a}),
        None => json!({
            "TrailARN": t.arn,
            "EventSelectors": t.basic.clone().unwrap_or_else(selectors::default_basic),
        }),
    }
}
