//! Rotation: the four steps of a rotation function, run in the background.
//!
//! The version being made is remembered on the secret (`_pending`) until the function stores
//! its value, so it shows as `AWSPENDING` from the start.

use crate::{epoch, invalid_parameter, invalid_request, SecretsManager, PREVIOUS, TURN};
use mcle_cloud_aws::targets;
use mcle_sdk::{CloudError, CloudId, CrudRecord, OpInput, Principal, RequestContext};
use serde_json::{json, Value};
use time::{Duration, OffsetDateTime};

pub(crate) const PENDING: &str = "AWSPENDING";
const STEPS: [&str; 4] = ["createSecret", "setSecret", "testSecret", "finishSecret"];

/// The days between rotations that `rules` ask for.
fn interval(rules: &Value) -> Result<Option<Duration>, CloudError> {
    let bad = || invalid_parameter("The rotation rules are not valid.");
    let days = &rules["AutomaticallyAfterDays"];
    let expression = rules["ScheduleExpression"].as_str();
    match (days.is_null(), expression) {
        (false, Some(_)) => Err(invalid_parameter(
            "You can't specify both AutomaticallyAfterDays and ScheduleExpression.",
        )),
        (false, None) => days
            .as_i64()
            .filter(|d| (1..=1000).contains(d))
            .map(|d| Some(Duration::days(d)))
            .ok_or_else(bad),
        (true, Some(e)) => {
            let (n, unit) = e
                .strip_prefix("rate(")
                .and_then(|r| r.strip_suffix(')'))
                .and_then(|r| r.split_once(' '))
                .ok_or_else(|| {
                    invalid_parameter("MCLE runs rate() rotation schedules, not cron() ones.")
                })?;
            let n: i64 = n.parse().ok().filter(|n| *n >= 1).ok_or_else(bad)?;
            match unit {
                "hour" | "hours" if n >= 4 => Ok(Some(Duration::hours(n))),
                "day" | "days" if n <= 999 => Ok(Some(Duration::days(n))),
                _ => Err(bad()),
            }
        }
        (true, None) => Ok(None),
    }
}

/// Whether a scheduled rotation's time has come.
fn due(body: &Value, now: OffsetDateTime) -> bool {
    body["RotationEnabled"] == true
        && body["NextRotationDate"]
            .as_f64()
            .is_some_and(|next| next <= now.unix_timestamp() as f64)
}

impl SecretsManager {
    /// The id of the version a rotation is making, if one is not finished.
    pub(crate) fn pending(&self, ctx: &RequestContext, rec: &CrudRecord) -> Option<String> {
        if let Some(token) = rec.body["_pending"].as_str() {
            return Some(token.to_string());
        }
        self.versions
            .get(&ctx.sandbox, &rec.id)
            .versions
            .iter()
            .find(|v| v.has(PENDING) && !v.has(crate::CURRENT) && !v.has(PREVIOUS))
            .map(|v| v.id.clone())
    }

    pub(crate) fn rotate_secret(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let secret_id = input.body_str("SecretId").unwrap_or_default();
        let rec = self.primary(ctx, secret_id)?;
        let b = &input.body;
        if !b["ExternalSecretRotationMetadata"].is_null()
            || !b["ExternalSecretRotationRoleArn"].is_null()
        {
            return Err(invalid_parameter(
                "MCLE rotates secrets with Lambda functions only.",
            ));
        }
        let mut body = rec.body.clone();
        if let Some(arn) = b["RotationLambdaARN"].as_str() {
            body["RotationLambdaARN"] = json!(arn);
        }
        let Some(function) = body["RotationLambdaARN"].as_str().map(str::to_string) else {
            return Err(invalid_request(
                "No Lambda rotation function ARN is associated with this secret.",
            ));
        };
        if !function.starts_with("arn:") || !function.contains(":function:") {
            return Err(invalid_parameter(
                "RotationLambdaARN is not a function ARN.",
            ));
        }
        let rules = match b.get("RotationRules") {
            Some(r) => r.clone(),
            None => body["RotationRules"].clone(),
        };
        let every = interval(&rules)?;
        let token = b["ClientRequestToken"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| self.host.ids.uuid().to_string());
        let started = self.pending(ctx, &rec);
        if started.as_deref().is_some_and(|p| p != token) {
            return Err(invalid_request(
                "A previous rotation isn't complete. That rotation will be reattempted.",
            ));
        }
        let now = self.host.clock.now();
        let immediately = b["RotateImmediately"].as_bool().unwrap_or(true);
        body["RotationEnabled"] = json!(true);
        if !rules.is_null() {
            body["RotationRules"] = rules;
        }
        match every {
            Some(every) => body["NextRotationDate"] = epoch(now + every),
            None => {
                if let Some(o) = body.as_object_mut() {
                    o.remove("NextRotationDate");
                }
            }
        }
        let has_value = !self
            .versions
            .get(&ctx.sandbox, &rec.id)
            .versions
            .iter()
            .any(|v| v.id == token);
        if immediately && has_value {
            body["_pending"] = json!(token);
        }
        let arn = body["ARN"].clone();
        let name = rec.name.clone();
        self.replace(ctx, rec.clone(), body)?;
        self.spawn_rotation(ctx, &rec.id, &function, &token, immediately)?;
        Ok(json!({"ARN": arn, "Name": name, "VersionId": token}))
    }

    pub(crate) fn cancel_rotation(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let rec = self.primary(ctx, input.body_str("SecretId").unwrap_or_default())?;
        if rec.body["RotationLambdaARN"].is_null() {
            return Err(invalid_request(
                "Rotation is not configured for this secret.",
            ));
        }
        let pending = self.pending(ctx, &rec);
        let mut body = rec.body.clone();
        body["RotationEnabled"] = json!(false);
        if let Some(o) = body.as_object_mut() {
            o.remove("NextRotationDate");
        }
        let mut out = json!({"ARN": body["ARN"], "Name": rec.name});
        if let Some(p) = pending {
            out["VersionId"] = json!(p);
        }
        self.replace(ctx, rec, body)?;
        Ok(out)
    }

    /// Starts a scheduled rotation whose time has come. Schedules are looked at when the
    /// secret is read.
    pub(crate) fn rotate_if_due(&self, ctx: &RequestContext, secret_id: &str) {
        let Some(rec) = self.find(ctx, secret_id) else {
            return;
        };
        let now = self.host.clock.now();
        if !due(&rec.body, now) || self.pending(ctx, &rec).is_some() || self.is_replica(ctx, &rec) {
            return;
        }
        let Some(function) = rec.body["RotationLambdaARN"].as_str().map(str::to_string) else {
            return;
        };
        let token = self.host.ids.uuid().to_string();
        let mut body = rec.body.clone();
        body["_pending"] = json!(token);
        if let Ok(Some(every)) = interval(&body["RotationRules"]) {
            body["NextRotationDate"] = epoch(now + every);
        }
        let id = rec.id.clone();
        if self.replace(ctx, rec, body).is_ok() {
            // Without a runtime the secret simply stays as it is.
            let _ = self.spawn_rotation(ctx, &id, &function, &token, true);
        }
    }

    fn spawn_rotation(
        &self,
        ctx: &RequestContext,
        id: &str,
        function: &str,
        token: &str,
        immediately: bool,
    ) -> Result<(), CloudError> {
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| CloudError::internal("no runtime for the rotation"))?;
        let me = self.me.get().cloned();
        let (ctx, id) = (ctx.clone(), id.to_string());
        let (function, token) = (function.to_string(), token.to_string());
        runtime.spawn(async move {
            let Some(me) = me.and_then(|m| m.upgrade()) else {
                return;
            };
            me.run_rotation(&ctx, &id, &function, &token, immediately)
                .await;
        });
        Ok(())
    }

    /// Runs the steps in order, stopping at the first that fails. Without `immediately`, only
    /// `testSecret` runs, to check the configuration.
    async fn run_rotation(
        &self,
        ctx: &RequestContext,
        id: &str,
        function: &str,
        token: &str,
        immediately: bool,
    ) {
        let Some(rec) = self.generic.engine().get(&ctx.sandbox, "secret", id) else {
            return;
        };
        let arn = rec.body["ARN"].as_str().unwrap_or_default().to_string();
        let steps = if immediately {
            &STEPS[..]
        } else {
            &STEPS[2..3]
        };
        let (region, account) = targets::location(function);
        for step in steps {
            let event = json!({"Step": step, "SecretId": arn, "ClientRequestToken": token});
            let who = targets::As {
                sandbox: &ctx.sandbox,
                principal: Principal {
                    cloud: Some(CloudId::AWS),
                    id: "secretsmanager.amazonaws.com".into(),
                    kind: "service".into(),
                    access_key: None,
                    account: Some(account.clone()),
                    region: Some(region.clone()),
                    claims: json!({ "service": "secretsmanager" }),
                },
                origin: targets::resource_id(&arn),
                depth: 1,
            };
            let call = targets::lambda_call(function, &event);
            match targets::invoke(&self.host, who, function, call).await {
                Ok(out) if targets::undelivered(&out).is_none() => {}
                _ => return,
            }
        }
        if !immediately {
            return;
        }
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(rec) = self.generic.engine().get(&ctx.sandbox, "secret", id) else {
            return;
        };
        let mut body = rec.body.clone();
        body["LastRotatedDate"] = epoch(self.host.clock.now());
        if let Some(o) = body.as_object_mut() {
            o.remove("_pending");
        }
        // The secret was read just now; a store that refuses it has nowhere to report to.
        let _ = self.replace(ctx, rec, body);
    }
}
