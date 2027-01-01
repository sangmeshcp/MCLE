//! What CloudFront checks before it accepts a distribution.

use crate::edge::config::{list, number, origin_ids, text};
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
