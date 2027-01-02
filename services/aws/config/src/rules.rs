//! Config rules and their evaluations. Only a custom Lambda rule is ever evaluated: its
//! function is invoked and answers with PutEvaluations.

use crate::{bad_value, error, location, page, tags_of, text, Config, Record};
use mcle_cloud_aws::targets::{self, Call};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;

const MAX_RULES: usize = 1000;
const TYPES: [&str; 4] = [
    "COMPLIANT",
    "NON_COMPLIANT",
    "NOT_APPLICABLE",
    "INSUFFICIENT_DATA",
];

pub(crate) fn frequency(f: &str) -> Result<(), CloudError> {
    [
        "One_Hour",
        "Three_Hours",
        "Six_Hours",
        "Twelve_Hours",
        "TwentyFour_Hours",
    ]
    .contains(&f)
    .then_some(())
    .ok_or_else(|| bad_value(format!("{f} is not an execution frequency")))
}

fn no_rule(name: &str) -> CloudError {
    error(
        "NoSuchConfigRuleException",
        format!("The ConfigRule '{name}' provided in the request is invalid."),
    )
}

/// The evaluations of one rule are stored under its name and this separator, which no rule name
/// ends in.
fn evaluations_of(rule: &str) -> String {
    format!("evaluation/{rule}\n")
}

impl Config {
    fn validate_source(&self, source: &Value) -> Result<(), CloudError> {
        let identifier = text(&source["SourceIdentifier"]);
        let details = source["SourceDetails"].as_array();
        for d in details.into_iter().flatten() {
            if d["EventSource"] != "aws.config" {
                return Err(bad_value("SourceDetails take the EventSource aws.config"));
            }
            if let Some(f) = d["MaximumExecutionFrequency"].as_str() {
                frequency(f)?;
            }
        }
        match source["Owner"].as_str() {
            Some("AWS") => {
                let ok = !identifier.is_empty()
                    && identifier
                        .bytes()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_');
                ok.then_some(()).ok_or_else(|| {
                    bad_value(format!("{identifier:?} is not a managed rule identifier"))
                })
            }
            Some("CUSTOM_LAMBDA") => match details.is_some_and(|d| !d.is_empty()) {
                true => Ok(()),
                false => Err(bad_value("a custom Lambda rule needs SourceDetails")),
            },
            Some("CUSTOM_POLICY") => {
                match source["CustomPolicyDetails"]["PolicyText"].is_string() {
                    true => Ok(()),
                    false => Err(bad_value("a custom policy rule needs CustomPolicyDetails")),
                }
            }
            _ => Err(bad_value("Owner is AWS, CUSTOM_LAMBDA or CUSTOM_POLICY")),
        }
    }

    pub(crate) async fn put_rule(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let rule = &b["ConfigRule"];
        let name = text(&rule["ConfigRuleName"]);
        if name.is_empty() || name.len() > 128 || name.chars().any(char::is_whitespace) {
            return Err(bad_value(
                "ConfigRuleName is 1 to 128 characters, no spaces",
            ));
        }
        self.require_recorder(ctx)?;
        self.validate_source(&rule["Source"])?;
        if let Some(p) = rule["InputParameters"].as_str() {
            if p.len() > 1024 || !serde_json::from_str::<Value>(p).is_ok_and(|v| v.is_object()) {
                return Err(bad_value(
                    "InputParameters is a JSON object of at most 1024 characters",
                ));
            }
        }
        if let Some(f) = rule["MaximumExecutionFrequency"].as_str() {
            frequency(f)?;
        }
        if rule["EvaluationModes"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|m| m["Mode"] != "DETECTIVE")
        {
            return Err(bad_value("MCLE supports only detective evaluation"));
        }
        if rule["Source"]["Owner"] == "CUSTOM_LAMBDA" {
            let function = text(&rule["Source"]["SourceIdentifier"]);
            let mut call = Call::new("lambda", "GetFunction", Value::Null);
            call.path.push(("FunctionName".into(), function.into()));
            if !function.starts_with("arn:aws:lambda:")
                || self.call(ctx, function, call).await.is_err()
            {
                return Err(bad_value(format!(
                    "The Lambda function {function} does not exist"
                )));
            }
        }
        let tags = tags_of(&b["Tags"])?;

        let _guard = self.lock();
        let (account, region) = location(ctx);
        let existing = self.get(ctx, "rule", name);
        let mut record = match existing {
            Some(r) => r,
            None => {
                if self.all(ctx, "rule").len() >= MAX_RULES {
                    return Err(error(
                        "MaxNumberOfConfigRulesExceededException",
                        format!("at most {MAX_RULES} rules"),
                    ));
                }
                let id = format!("config-rule-{}", self.host.ids.alnum(6).to_lowercase());
                Record {
                    view: json!({
                        "ConfigRuleId": id,
                        "ConfigRuleArn": format!("arn:aws:config:{region}:{account}:config-rule/{id}"),
                    }),
                    tags,
                    extra: Value::Null,
                }
            }
        };
        let mut view = rule.clone();
        view["ConfigRuleId"] = record.view["ConfigRuleId"].clone();
        view["ConfigRuleArn"] = record.view["ConfigRuleArn"].clone();
        view["ConfigRuleState"] = json!("ACTIVE");
        view["EvaluationModes"] = json!([{"Mode": "DETECTIVE"}]);
        record.view = view;
        self.put(ctx, "rule", name, &record)?;
        Ok(json!({}))
    }

    /// The rules `names` asks for, or all of them.
    fn rules(
        &self,
        ctx: &RequestContext,
        names: &Value,
    ) -> Result<Vec<(String, Record)>, CloudError> {
        let mut all = self.all(ctx, "rule");
        let names: Vec<&str> = names.as_array().into_iter().flatten().map(text).collect();
        if !names.is_empty() {
            for n in &names {
                if !all.iter().any(|(have, _)| have == n) {
                    return Err(no_rule(n));
                }
            }
            all.retain(|(n, _)| names.contains(&n.as_str()));
        }
        Ok(all)
    }

    pub(crate) fn describe_rules(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (rules, next) = page(
            self.rules(ctx, &b["ConfigRuleNames"])?,
            &Value::Null,
            &b["NextToken"],
            25,
        )?;
        let mut out = json!({"ConfigRules": rules.into_iter().map(|r| r.view).collect::<Vec<_>>()});
        if let Some(n) = next {
            out["NextToken"] = json!(n);
        }
        Ok(out)
    }

    pub(crate) fn delete_rule(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let name = text(&b["ConfigRuleName"]);
        self.delete(ctx, "rule", name)
            .ok_or_else(|| no_rule(name))?;
        for (n, _) in self.all(ctx, &evaluations_of(name)) {
            self.delete(ctx, &evaluations_of(name), &n);
        }
        for (token, r) in self.all(ctx, "token") {
            if r.view == name {
                self.delete(ctx, "token", &token);
            }
        }
        Ok(json!({}))
    }

    pub(crate) async fn evaluate_rules(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        if b["ConfigRuleNames"].as_array().is_none_or(Vec::is_empty) {
            return Err(bad_value("ConfigRuleNames is required"));
        }
        let rules = self.rules(ctx, &b["ConfigRuleNames"])?;
        for (name, r) in &rules {
            let scheduled = r.view["Source"]["SourceDetails"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|d| d["MessageType"] == "ScheduledNotification");
            if r.view["Source"]["Owner"] != "CUSTOM_LAMBDA" || !scheduled {
                return Err(bad_value(format!(
                    "MCLE cannot evaluate {name}: it evaluates only custom Lambda rules with a \
                     ScheduledNotification trigger"
                )));
            }
        }
        let (account, _) = location(ctx);
        let role = self
            .require_recorder(ctx)
            .map(|(_, r)| r.view["roleARN"].clone())?;
        let time = self.host.clock.now().format(&Rfc3339).unwrap_or_default();
        for (name, r) in rules {
            let token = self.host.ids.hex(32);
            let record = Record {
                view: json!(name),
                ..Record::default()
            };
            self.put(ctx, "token", &token, &record)?;
            let arn = text(&r.view["ConfigRuleArn"]);
            let invoking = json!({
                "awsAccountId": account, "notificationCreationTime": time,
                "messageType": "ScheduledNotification", "recordVersion": "1.0",
            });
            let parameters = r.view["InputParameters"].as_str().unwrap_or("{}");
            let event = json!({
                "version": "1.0", "invokingEvent": invoking.to_string(),
                "ruleParameters": parameters, "resultToken": token, "eventLeftScope": false,
                "executionRoleArn": role, "configRuleArn": arn, "configRuleName": name,
                "configRuleId": r.view["ConfigRuleId"], "accountId": account,
            });
            let function = text(&r.view["Source"]["SourceIdentifier"]);
            let mut call = targets::lambda_call(function, &event);
            call.headers
                .push(("x-amz-invocation-type".into(), "Event".into()));
            self.call(ctx, function, call).await?;
        }
        Ok(json!({}))
    }

    pub(crate) fn put_evaluations(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let list = b["Evaluations"].as_array().cloned().unwrap_or_default();
        if list.len() > 100 {
            return Err(bad_value("at most 100 evaluations"));
        }
        for e in &list {
            let ok = !text(&e["ComplianceResourceType"]).is_empty()
                && !text(&e["ComplianceResourceId"]).is_empty()
                && TYPES.contains(&text(&e["ComplianceType"]))
                && e["OrderingTimestamp"].is_number();
            if !ok {
                return Err(bad_value(
                    "an evaluation needs ComplianceResourceType, ComplianceResourceId, \
                     ComplianceType and OrderingTimestamp",
                ));
            }
        }
        if b["TestMode"] == true {
            return Ok(json!({"FailedEvaluations": []}));
        }
        let _guard = self.lock();
        let rule = self
            .get(ctx, "token", text(&b["ResultToken"]))
            .ok_or_else(|| error("InvalidResultTokenException", "the result token is invalid"))?;
        let kind = evaluations_of(text(&rule.view));
        let now = self.now();
        for mut e in list {
            let name = format!(
                "{}\n{}",
                text(&e["ComplianceResourceType"]),
                text(&e["ComplianceResourceId"])
            );
            let older = self.get(ctx, &kind, &name).is_some_and(|old| {
                old.view["OrderingTimestamp"].as_f64() > e["OrderingTimestamp"].as_f64()
            });
            if older {
                continue;
            }
            e["ResultRecordedTime"] = json!(now);
            let record = Record {
                view: e,
                ..Record::default()
            };
            self.put(ctx, &kind, &name, &record)?;
        }
        Ok(json!({"FailedEvaluations": []}))
    }

    /// A rule's verdict and the number of resources that gave it.
    fn verdict(&self, ctx: &RequestContext, rule: &str) -> (&'static str, usize) {
        let all = self.all(ctx, &evaluations_of(rule));
        let count = |t: &str| {
            all.iter()
                .filter(|(_, r)| r.view["ComplianceType"] == t)
                .count()
        };
        match (count("NON_COMPLIANT"), count("COMPLIANT")) {
            (0, 0) => ("INSUFFICIENT_DATA", 0),
            (0, n) => ("COMPLIANT", n),
            (n, _) => ("NON_COMPLIANT", n),
        }
    }

    pub(crate) fn compliance_by_rule(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let wanted: Vec<&str> = b["ComplianceTypes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(text)
            .collect();
        let verdicts = self
            .rules(ctx, &b["ConfigRuleNames"])?
            .into_iter()
            .filter_map(|(name, _)| {
                let (verdict, n) = self.verdict(ctx, &name);
                if !wanted.is_empty() && !wanted.contains(&verdict) {
                    return None;
                }
                let mut compliance = json!({ "ComplianceType": verdict });
                if n > 0 {
                    compliance["ComplianceContributorCount"] =
                        json!({"CappedCount": n.min(100), "CapExceeded": n > 100});
                }
                let v = json!({"ConfigRuleName": name, "Compliance": compliance});
                Some((name, v))
            })
            .collect();
        let (list, next) = page(verdicts, &Value::Null, &b["NextToken"], 25)?;
        let mut out = json!({ "ComplianceByConfigRules": list });
        if let Some(n) = next {
            out["NextToken"] = json!(n);
        }
        Ok(out)
    }

    pub(crate) fn compliance_details(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = text(&b["ConfigRuleName"]);
        if self.get(ctx, "rule", name).is_none() {
            return Err(no_rule(name));
        }
        let wanted: Vec<&str> = b["ComplianceTypes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(text)
            .collect();
        let results = self
            .all(ctx, &evaluations_of(name))
            .into_iter()
            .filter(|(_, r)| wanted.is_empty() || wanted.contains(&text(&r.view["ComplianceType"])))
            .map(|(k, r)| {
                let e = r.view;
                let mut out = json!({
                    "EvaluationResultIdentifier": {
                        "EvaluationResultQualifier": {
                            "ConfigRuleName": name,
                            "ResourceType": e["ComplianceResourceType"],
                            "ResourceId": e["ComplianceResourceId"],
                        },
                        "OrderingTimestamp": e["OrderingTimestamp"],
                    },
                    "ComplianceType": e["ComplianceType"],
                    "ResultRecordedTime": e["ResultRecordedTime"],
                });
                if let Some(a) = e["Annotation"].as_str() {
                    out["Annotation"] = json!(a);
                }
                (k, out)
            })
            .collect();
        let (list, next) = page(results, &b["Limit"], &b["NextToken"], 100)?;
        let mut out = json!({ "EvaluationResults": list });
        if let Some(n) = next {
            out["NextToken"] = json!(n);
        }
        Ok(out)
    }
}
