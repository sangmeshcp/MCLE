//! What CloudFront checks before it accepts a distribution.

use crate::edge::config::{list, number, origin_ids, text, truthy};
use crate::{err, CloudFront};
use mcle_cloud_aws::cloudfront as adapter;
use mcle_sdk::{CloudError, RequestContext};
use serde_json::Value;

const FAILOVER_CODES: [u64; 9] = [400, 403, 404, 416, 429, 500, 502, 503, 504];

fn invalid(message: impl Into<String>) -> CloudError {
    err(400, "InvalidArgument", message)
}

fn bad_function(message: impl Into<String>) -> CloudError {
    err(400, "InvalidFunctionAssociation", message)
}

impl CloudFront {
    /// `current` is the distribution being updated.
    pub(crate) fn check_distribution(
        &self,
        ctx: &RequestContext,
        config: &Value,
        current: Option<&str>,
    ) -> Result<(), CloudError> {
        let origins = origin_ids(config);
        let groups = crate::items(&config["OriginGroups"], "OriginGroup");
        for group in &groups {
            let members: Vec<String> = list(group, "Members", "OriginGroupMember")
                .iter()
                .map(|m| text(m, "OriginId").to_string())
                .collect();
            if members.len() != 2 || members.iter().any(|m| !origins.contains(m)) {
                return Err(invalid(
                    "An origin group must name two origins of the distribution.",
                ));
            }
            let codes = list(&group["FailoverCriteria"], "StatusCodes", "StatusCode");
            if codes.is_empty()
                || codes
                    .iter()
                    .any(|c| !number(c).is_some_and(|c| FAILOVER_CODES.contains(&c)))
            {
                return Err(invalid(
                    "The origin group has an invalid failover status code.",
                ));
            }
        }
        let behaviours = std::iter::once(config["DefaultCacheBehavior"].clone())
            .chain(crate::items(&config["CacheBehaviors"], "CacheBehavior"));
        for (i, behaviour) in behaviours.enumerate() {
            let target = text(&behaviour, "TargetOriginId");
            if !origins.iter().any(|o| o == target) && !groups.iter().any(|g| g["Id"] == target) {
                return Err(err(
                    404,
                    "NoSuchOrigin",
                    "One or more of your origins or origin groups do not exist.",
                ));
            }
            if i > 0 && text(&behaviour, "PathPattern").is_empty() {
                return Err(invalid("A cache behaviour needs a path pattern."));
            }
            for (field, kind, code) in [
                ("CachePolicyId", crate::CACHE_POLICY, "NoSuchCachePolicy"),
                (
                    "OriginRequestPolicyId",
                    crate::ORIGIN_REQUEST_POLICY,
                    "NoSuchOriginRequestPolicy",
                ),
                (
                    "ResponseHeadersPolicyId",
                    crate::RESPONSE_HEADERS_POLICY,
                    "NoSuchResponseHeadersPolicy",
                ),
            ] {
                let id = text(&behaviour, field);
                if !id.is_empty() && self.body_of(ctx, kind, id).is_err() {
                    return Err(err(404, code, format!("The policy {id} does not exist.")));
                }
            }
            self.check_associations(ctx, &behaviour)?;
            self.check_edge_functions(ctx, &behaviour)?;
        }
        self.check_aliases(ctx, config, current)
    }

    fn check_aliases(
        &self,
        ctx: &RequestContext,
        config: &Value,
        current: Option<&str>,
    ) -> Result<(), CloudError> {
        let wanted = adapter::aliases(config);
        let taken = self
            .engine
            .list(&ctx.sandbox, crate::DISTRIBUTION.ty, "")
            .iter()
            .filter(|d| current != d.body["Id"].as_str())
            .flat_map(|d| adapter::aliases(&d.body["Config"]))
            .any(|a| wanted.contains(&a));
        if taken {
            return Err(err(
                409,
                "CNAMEAlreadyExists",
                "One or more of the CNAMEs you provided are already associated with a different resource.",
            ));
        }
        Ok(())
    }

    fn check_associations(
        &self,
        ctx: &RequestContext,
        behaviour: &Value,
    ) -> Result<(), CloudError> {
        let functions = list(behaviour, "FunctionAssociations", "FunctionAssociation");
        let lambdas = list(
            behaviour,
            "LambdaFunctionAssociations",
            "LambdaFunctionAssociation",
        );
        let mut seen = Vec::new();
        for a in &functions {
            let event = text(a, "EventType");
            if !matches!(event, "viewer-request" | "viewer-response") {
                return Err(bad_function(
                    "CloudFront Functions can only be associated with viewer request and viewer response events.",
                ));
            }
            if seen.contains(&event) {
                return Err(bad_function(format!("{event} has two functions.")));
            }
            seen.push(event);
            let arn = text(a, "FunctionARN");
            let name = arn.rsplit('/').next().unwrap_or_default();
            let published = self.function_record(ctx, name).ok().is_some_and(|r| {
                !r.body["Live"].is_null() && arn == Self::arn(ctx, "function", name)
            });
            if !published {
                return Err(bad_function(format!(
                    "The function association {arn} is not a function published to the LIVE stage."
                )));
            }
        }
        let viewer = |e: &str| e.starts_with("viewer-");
        if !functions.is_empty() && lambdas.iter().any(|l| viewer(text(l, "EventType"))) {
            return Err(bad_function(
                "A behaviour can't use CloudFront Functions and Lambda@Edge for viewer events at the same time.",
            ));
        }
        Ok(())
    }
}

const EVENTS: [&str; 4] = [
    "viewer-request",
    "viewer-response",
    "origin-request",
    "origin-response",
];

fn bad_edge(message: impl Into<String>) -> CloudError {
    err(400, "InvalidLambdaFunctionAssociation", message)
}

impl CloudFront {
    fn check_edge_functions(
        &self,
        ctx: &RequestContext,
        behaviour: &Value,
    ) -> Result<(), CloudError> {
        let mut seen = Vec::new();
        for a in list(
            behaviour,
            "LambdaFunctionAssociations",
            "LambdaFunctionAssociation",
        ) {
            let event = text(&a, "EventType");
            if !EVENTS.contains(&event) || seen.iter().any(|s| s == event) {
                return Err(bad_edge(format!("Invalid or repeated event type {event}.")));
            }
            seen.push(event.to_string());
            if truthy(&a["IncludeBody"]) && !event.ends_with("-request") {
                return Err(bad_edge("IncludeBody is only for request events."));
            }
            self.check_edge_function(ctx, text(&a, "LambdaFunctionARN"), event)?;
        }
        Ok(())
    }

    fn check_edge_function(
        &self,
        ctx: &RequestContext,
        arn: &str,
        event: &str,
    ) -> Result<(), CloudError> {
        let parts: Vec<&str> = arn.split(':').collect();
        let ["arn", _, "lambda", region, account, "function", name, version] = parts.as_slice()
        else {
            return Err(bad_edge(format!(
                "The function ARN must reference a specific function version: {arn}"
            )));
        };
        if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad_edge(format!(
                "The function ARN must reference a numbered version, not {version}."
            )));
        }
        if *region != "us-east-1" {
            return Err(bad_edge("The function must be in us-east-1."));
        }
        if *account != crate::account(ctx) {
            return Err(bad_edge(
                "The function must be in the distribution's account.",
            ));
        }
        let snapshot = self
            .engine
            .get(
                &ctx.sandbox,
                "function",
                &format!("{account}/{region}/{name}"),
            )
            .and_then(|r| {
                r.body["_versions"]
                    .as_array()?
                    .iter()
                    .find(|v| v["Version"] == *version)
                    .cloned()
            })
            .ok_or_else(|| bad_edge(format!("The function version {arn} does not exist.")))?;
        let viewer = event.starts_with("viewer-");
        let limit = |what: &str| {
            Err(bad_edge(format!(
                "A function for {event} cannot have {what}."
            )))
        };
        let set = |v: &Value| v.as_object().is_some_and(|o| !o.is_empty());
        if set(&snapshot["Environment"]["Variables"]) {
            return limit("environment variables");
        }
        if number(&snapshot["Timeout"]).unwrap_or(3) > if viewer { 5 } else { 30 } {
            return limit("a timeout over the limit (5 seconds viewer, 30 origin)");
        }
        if viewer && number(&snapshot["MemorySize"]).unwrap_or(128) > 128 {
            return limit("more than 128 MB of memory");
        }
        if number(&snapshot["CodeSize"]).unwrap_or(0) > if viewer { 1 << 20 } else { 50 << 20 } {
            return limit("a package over the size limit (1 MB viewer, 50 MB origin)");
        }
        let runtime = text(&snapshot, "Runtime");
        if snapshot["PackageType"] == "Image"
            || !(runtime.starts_with("nodejs") || runtime.starts_with("python"))
        {
            return limit("a runtime other than Node.js or Python");
        }
        if snapshot["Architectures"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == "arm64"))
        {
            return limit("the arm64 architecture");
        }
        if snapshot["Layers"].as_array().is_some_and(|l| !l.is_empty()) {
            return limit("layers");
        }
        if !text(&snapshot["VpcConfig"], "VpcId").is_empty() {
            return limit("a VPC configuration");
        }
        if number(&snapshot["EphemeralStorage"]["Size"]).unwrap_or(512) > 512 {
            return limit("more than 512 MB of ephemeral storage");
        }
        self.check_edge_role(ctx, account, text(&snapshot, "Role"))
    }

    /// A role that IAM knows must trust Lambda@Edge.
    fn check_edge_role(
        &self,
        ctx: &RequestContext,
        account: &str,
        role: &str,
    ) -> Result<(), CloudError> {
        let name = role.rsplit('/').next().unwrap_or_default();
        let Some(record) = self
            .engine
            .get(&ctx.sandbox, "role", &format!("{account}/{name}"))
        else {
            return Ok(());
        };
        let trust = record.body["AssumeRolePolicyDocument"]
            .as_str()
            .unwrap_or_default();
        if !trust.contains("edgelambda.amazonaws.com") {
            return Err(bad_edge(
                "The function execution role must be assumable with edgelambda.amazonaws.com as well as lambda.amazonaws.com principals.",
            ));
        }
        Ok(())
    }
}
