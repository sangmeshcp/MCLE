//! What each resource must look like, what Azure fills in, and who refers to whom.

use crate::Cdn;
use mcle_cloud_azure::shaper::GENERIC_RESOURCE;
use mcle_sdk::{CloudError, Host, RequestContext};
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Profile,
    Endpoint,
    OriginGroup,
    Origin,
    Route,
    RuleSet,
    Rule,
    CustomDomain,
}

const KINDS: [(Kind, &str); 8] = [
    (Kind::Profile, "profile"),
    (Kind::Endpoint, "endpoint"),
    (Kind::OriginGroup, "origin_group"),
    (Kind::Origin, "origin"),
    (Kind::Route, "route"),
    (Kind::RuleSet, "rule_set"),
    (Kind::Rule, "rule"),
    (Kind::CustomDomain, "custom_domain"),
];

impl Kind {
    pub(crate) fn of(resource: &str) -> Option<Kind> {
        KINDS.iter().find(|(_, r)| *r == resource).map(|(k, _)| *k)
    }

    pub(crate) fn resource(self) -> &'static str {
        KINDS
            .iter()
            .find(|(k, _)| *k == self)
            .map_or(GENERIC_RESOURCE, |(_, r)| r)
    }

    pub(crate) fn parent(self) -> Option<Kind> {
        match self {
            Kind::Profile => None,
            Kind::Origin => Some(Kind::OriginGroup),
            Kind::Route => Some(Kind::Endpoint),
            Kind::Rule => Some(Kind::RuleSet),
            _ => Some(Kind::Profile),
        }
    }
}

const SKUS: [&str; 7] = [
    "Standard_AzureFrontDoor",
    "Premium_AzureFrontDoor",
    "Standard_Microsoft",
    "Standard_Akamai",
    "Standard_Verizon",
    "Premium_Verizon",
    "Standard_ChinaCdn",
];

pub(crate) fn bad_request(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("BadRequest")
}

pub(crate) fn not_found(id: &str) -> CloudError {
    CloudError::not_found(format!("The Resource '{id}' was not found."))
        .with_code("ResourceNotFound")
}

fn last(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or_default()
}

/// The id of the profile that `id` is under.
fn profile_of(id: &str) -> String {
    let lower = id.to_ascii_lowercase();
    match lower.find("/profiles/") {
        Some(at) => {
            let rest = &lower[at + "/profiles/".len()..];
            let end = rest.find('/').map_or(lower.len(), |i| at + 10 + i);
            lower[..end].to_string()
        }
        None => lower,
    }
}

fn one_of(value: &Value, allowed: &[&str], what: &str) -> Result<(), CloudError> {
    match value {
        Value::Null => Ok(()),
        Value::String(s) if allowed.iter().any(|a| a.eq_ignore_ascii_case(s)) => Ok(()),
        _ => Err(bad_request(format!(
            "'{what}' must be one of {}.",
            allowed.join(", ")
        ))),
    }
}

fn within(value: &Value, min: i64, max: i64, what: &str) -> Result<(), CloudError> {
    match value {
        Value::Null => Ok(()),
        v if v.as_i64().is_some_and(|n| (min..=max).contains(&n)) => Ok(()),
        _ => Err(bad_request(format!(
            "'{what}' must be between {min} and {max}."
        ))),
    }
}

/// `value` as a list of `{"id": …}` references.
fn refs(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str())
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_ascii_lowercase))
        .collect()
}

/// The protocols, patterns and domains of a route, with the defaults applied.
fn reach(route: &Value) -> (Vec<String>, Vec<String>, Vec<String>) {
    let p = &route["properties"];
    let mut protocols = strings(&p["supportedProtocols"]);
    if protocols.is_empty() {
        protocols = vec!["http".into(), "https".into()];
    }
    let mut domains: Vec<String> = refs(&p["customDomains"])
        .map(str::to_ascii_lowercase)
        .collect();
    if p["linkToDefaultDomain"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("Enabled"))
    {
        domains.push("default".into());
    }
    (protocols, strings(&p["patternsToMatch"]), domains)
}

fn overlap(a: &[String], b: &[String]) -> bool {
    a.iter().any(|x| b.contains(x))
}

pub(crate) fn validation(host: &Host) -> Value {
    let expires = host.clock.now() + time::Duration::days(7);
    json!({
        "validationToken": host.ids.uuid().to_string().replace('-', ""),
        "expirationDate": expires
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
    })
}

fn default(target: &mut Value, value: Value) {
    if target.is_null() {
        *target = value;
    }
}

/// Fill in what Azure computes. What it computed on creation is kept.
pub(crate) fn normalize(host: &Host, kind: Kind, previous: Option<&Value>, body: &mut Value) {
    let was = |path: &str| previous.and_then(|p| p.pointer(path)).cloned();
    let id = body["id"].as_str().unwrap_or_default().to_string();
    let mut segments = id.rsplit('/');
    let name = segments.next().unwrap_or_default().to_string();
    let owner = segments.nth(1).unwrap_or_default().to_string();
    let afd = body["sku"]["name"]
        .as_str()
        .is_some_and(|s| s.ends_with("AzureFrontDoor"));
    if !body["properties"].is_object() {
        body["properties"] = json!({});
    }
    if kind == Kind::Profile {
        body["kind"] = json!(if afd { "frontdoor" } else { "cdn" });
    }
    let p = &mut body["properties"];
    p["provisioningState"] = json!("Succeeded");
    if kind != Kind::Profile {
        p["deploymentStatus"] = json!("NotStarted");
    }
    let enabled = json!("Enabled");
    match kind {
        Kind::Profile => {
            p["resourceState"] = json!("Active");
            p["frontDoorId"] = was("/properties/frontDoorId")
                .unwrap_or_else(|| json!(host.ids.uuid().to_string()));
            default(&mut p["originResponseTimeoutSeconds"], json!(60));
        }
        Kind::Endpoint => {
            p["hostName"] = was("/properties/hostName").unwrap_or_else(|| {
                let hash: String = host.ids.uuid().simple().to_string()[..16].into();
                json!(format!(
                    "{}-{hash}.z01.azurefd.net",
                    name.to_ascii_lowercase()
                ))
            });
            p["profileName"] = json!(owner);
            default(&mut p["enabledState"], enabled);
        }
        Kind::OriginGroup => {
            p["profileName"] = json!(owner);
            default(&mut p["loadBalancingSettings"], json!({}));
            let lb = &mut p["loadBalancingSettings"];
            default(&mut lb["sampleSize"], json!(4));
            default(&mut lb["successfulSamplesRequired"], json!(3));
            default(&mut lb["additionalLatencyInMilliseconds"], json!(50));
            default(&mut p["sessionAffinityState"], json!("Disabled"));
            default(
                &mut p["trafficRestorationTimeToHealedOrNewEndpointsInMinutes"],
                json!(10),
            );
        }
        Kind::Origin => {
            p["originGroupName"] = json!(owner);
            default(&mut p["httpPort"], json!(80));
            default(&mut p["httpsPort"], json!(443));
            default(&mut p["priority"], json!(1));
            default(&mut p["weight"], json!(500));
            default(&mut p["enabledState"], enabled);
            default(&mut p["enforceCertificateNameCheck"], json!(true));
        }
        Kind::Route => {
            p["endpointName"] = json!(owner);
            default(&mut p["supportedProtocols"], json!(["Http", "Https"]));
            default(&mut p["forwardingProtocol"], json!("MatchRequest"));
            default(&mut p["linkToDefaultDomain"], json!("Disabled"));
            default(&mut p["httpsRedirect"], json!("Disabled"));
            default(&mut p["enabledState"], enabled);
            default(&mut p["customDomains"], json!([]));
            default(&mut p["ruleSets"], json!([]));
        }
        Kind::RuleSet => p["profileName"] = json!(owner),
        Kind::Rule => {
            p["ruleSetName"] = json!(owner);
            default(&mut p["matchProcessingBehavior"], json!("Continue"));
            default(&mut p["conditions"], json!([]));
        }
        Kind::CustomDomain => {
            p["profileName"] = json!(owner);
            p["domainValidationState"] =
                was("/properties/domainValidationState").unwrap_or_else(|| json!("Pending"));
            p["validationProperties"] =
                was("/properties/validationProperties").unwrap_or_else(|| validation(host));
            default(
                &mut p["tlsSettings"],
                json!({"certificateType": "ManagedCertificate", "minimumTlsVersion": "TLS12"}),
            );
        }
    }
}

/// Names Front Door restricts beyond what ARM does.
fn check_name(kind: Kind, name: &str) -> Result<(), CloudError> {
    let ok = match kind {
        Kind::RuleSet | Kind::Rule => {
            name.starts_with(|c: char| c.is_ascii_alphabetic())
                && name.len() <= if kind == Kind::RuleSet { 60 } else { 260 }
                && name.chars().all(|c| c.is_ascii_alphanumeric())
        }
        _ => {
            let max = if kind == Kind::Endpoint { 46 } else { 260 };
            !name.is_empty()
                && name.len() <= max
                && !name.starts_with('-')
                && !name.ends_with('-')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        }
    };
    if ok {
        Ok(())
    } else {
        Err(bad_request(format!("The name '{name}' is not valid.")))
    }
}

impl Cdn {
    pub(crate) fn validate(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        id: &str,
        previous: Option<&Value>,
        next: &Value,
    ) -> Result<(), CloudError> {
        if previous.is_none() {
            check_name(kind, last(id))?;
        }
        let p = &next["properties"];
        one_of(&p["enabledState"], &["Enabled", "Disabled"], "enabledState")?;
        match kind {
            Kind::Profile => {
                let sku = next["sku"]["name"]
                    .as_str()
                    .ok_or_else(|| bad_request("'sku.name' is required."))?;
                one_of(&next["sku"]["name"], &SKUS, "sku.name")?;
                if next["location"].as_str().is_none_or(str::is_empty) {
                    return Err(bad_request("'location' is required."));
                }
                if previous.is_some_and(|o| {
                    !o["sku"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .eq_ignore_ascii_case(sku)
                }) {
                    return Err(bad_request("The SKU of a profile cannot be changed."));
                }
                within(
                    &p["originResponseTimeoutSeconds"],
                    16,
                    240,
                    "originResponseTimeoutSeconds",
                )?;
            }
            Kind::Endpoint => {
                if next["location"].as_str().is_none_or(str::is_empty) {
                    return Err(bad_request("'location' is required."));
                }
            }
            Kind::OriginGroup => {
                let lb = &p["loadBalancingSettings"];
                within(&lb["sampleSize"], 0, 255, "sampleSize")?;
                within(
                    &lb["successfulSamplesRequired"],
                    0,
                    255,
                    "successfulSamplesRequired",
                )?;
                within(
                    &lb["additionalLatencyInMilliseconds"],
                    0,
                    1000,
                    "additionalLatencyInMilliseconds",
                )?;
                if lb["successfulSamplesRequired"].as_i64().unwrap_or(3)
                    > lb["sampleSize"].as_i64().unwrap_or(4)
                {
                    return Err(bad_request(
                        "'successfulSamplesRequired' cannot exceed 'sampleSize'.",
                    ));
                }
                let probe = &p["healthProbeSettings"];
                within(
                    &probe["probeIntervalInSeconds"],
                    1,
                    255,
                    "probeIntervalInSeconds",
                )?;
                one_of(
                    &probe["probeProtocol"],
                    &["Http", "Https", "NotSet"],
                    "probeProtocol",
                )?;
                one_of(
                    &probe["probeRequestType"],
                    &["GET", "HEAD", "NotSet"],
                    "probeRequestType",
                )?;
                one_of(
                    &p["sessionAffinityState"],
                    &["Enabled", "Disabled"],
                    "sessionAffinityState",
                )?;
            }
            Kind::Origin => {
                if p["hostName"]
                    .as_str()
                    .is_none_or(|h| h.is_empty() || h.contains('/') || h.contains(' '))
                {
                    return Err(bad_request("'hostName' must be a host name or address."));
                }
                within(&p["httpPort"], 1, 65535, "httpPort")?;
                within(&p["httpsPort"], 1, 65535, "httpsPort")?;
                within(&p["priority"], 1, 5, "priority")?;
                within(&p["weight"], 1, 1000, "weight")?;
            }
            Kind::Route => self.validate_route(ctx, id, next)?,
            Kind::RuleSet => {}
            Kind::Rule => {
                if p["order"].as_i64().is_none_or(|n| n < 0) {
                    return Err(bad_request("'order' must be a number from 0."));
                }
                let count = |v: &Value| v.as_array().map_or(0, Vec::len);
                if !(1..=5).contains(&count(&p["actions"])) {
                    return Err(bad_request("A rule needs from 1 to 5 actions."));
                }
                if count(&p["conditions"]) > 10 {
                    return Err(bad_request("A rule takes at most 10 conditions."));
                }
                for item in p["actions"]
                    .as_array()
                    .into_iter()
                    .chain(p["conditions"].as_array())
                    .flatten()
                {
                    if item["name"].as_str().is_none_or(str::is_empty)
                        || !item["parameters"].is_object()
                    {
                        return Err(bad_request(
                            "Every condition and action needs 'name' and 'parameters'.",
                        ));
                    }
                }
                one_of(
                    &p["matchProcessingBehavior"],
                    &["Continue", "Stop"],
                    "matchProcessingBehavior",
                )?;
            }
            Kind::CustomDomain => {
                let host = p["hostName"]
                    .as_str()
                    .filter(|h| h.contains('.') && !h.contains(['/', ' ', ':']))
                    .ok_or_else(|| bad_request("'hostName' must be a domain name."))?;
                if previous.is_some_and(|o| {
                    !o["properties"]["hostName"]
                        .as_str()
                        .unwrap_or_default()
                        .eq_ignore_ascii_case(host)
                }) {
                    return Err(bad_request("'hostName' cannot be changed."));
                }
                let taken = self.below(ctx, kind, &profile_of(id)).into_iter().any(|r| {
                    !r.id.eq_ignore_ascii_case(id)
                        && r.body["properties"]["hostName"]
                            .as_str()
                            .is_some_and(|h| h.eq_ignore_ascii_case(host))
                });
                if taken {
                    return Err(CloudError::conflict(format!(
                        "The host name '{host}' is already added to this profile."
                    ))
                    .with_code("Conflict"));
                }
                if p["tlsSettings"]["certificateType"]
                    .as_str()
                    .is_some_and(|t| !t.eq_ignore_ascii_case("ManagedCertificate"))
                {
                    return Err(bad_request("MCLE supports only managed certificates."));
                }
            }
        }
        Ok(())
    }

    fn validate_route(
        &self,
        ctx: &RequestContext,
        id: &str,
        next: &Value,
    ) -> Result<(), CloudError> {
        let p = &next["properties"];
        let profile = profile_of(id);
        let in_profile = |kind: Kind, target: &str| -> Result<(), CloudError> {
            if profile_of(target) == profile && self.record(ctx, kind, target).is_some() {
                Ok(())
            } else {
                Err(bad_request(format!(
                    "The referenced resource '{target}' was not found in this profile."
                )))
            }
        };
        let group = p["originGroup"]["id"]
            .as_str()
            .ok_or_else(|| bad_request("'originGroup' is required."))?;
        in_profile(Kind::OriginGroup, group)?;
        if self.below(ctx, Kind::Origin, group).is_empty() {
            return Err(bad_request(
                "The origin group of a route needs at least one origin.",
            ));
        }
        for domain in refs(&p["customDomains"]) {
            in_profile(Kind::CustomDomain, domain)?;
        }
        for set in refs(&p["ruleSets"]) {
            in_profile(Kind::RuleSet, set)?;
        }
        let patterns = strings(&p["patternsToMatch"]);
        if patterns.is_empty() || patterns.iter().any(|s| !s.starts_with('/')) {
            return Err(bad_request(
                "'patternsToMatch' must list paths that start with '/'.",
            ));
        }
        for protocol in strings(&p["supportedProtocols"]) {
            one_of(&json!(protocol), &["Http", "Https"], "supportedProtocols")?;
        }
        one_of(
            &p["forwardingProtocol"],
            &["HttpOnly", "HttpsOnly", "MatchRequest"],
            "forwardingProtocol",
        )?;
        one_of(
            &p["linkToDefaultDomain"],
            &["Enabled", "Disabled"],
            "linkToDefaultDomain",
        )?;
        one_of(
            &p["httpsRedirect"],
            &["Enabled", "Disabled"],
            "httpsRedirect",
        )?;
        let (protocols, patterns, domains) = reach(next);
        let redirect = p["httpsRedirect"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("Enabled"));
        if redirect && protocols.len() < 2 {
            return Err(bad_request(
                "'httpsRedirect' needs both Http and Https in 'supportedProtocols'.",
            ));
        }
        let endpoint = id.rsplit_once("/routes/").map_or(id, |(e, _)| e);
        for other in self.below(ctx, Kind::Route, endpoint) {
            if other.id.eq_ignore_ascii_case(id) {
                continue;
            }
            let (a, b, c) = reach(&other.body);
            if overlap(&protocols, &a) && overlap(&patterns, &b) && overlap(&domains, &c) {
                return Err(CloudError::conflict(format!(
                    "The route conflicts with route '{}': same domain, protocol and path.",
                    last(&other.id)
                ))
                .with_code("Conflict"));
            }
        }
        Ok(())
    }

    /// Origin groups, rule sets and custom domains cannot go while a route names them.
    pub(crate) fn refuse_if_used(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        id: &str,
    ) -> Result<(), CloudError> {
        let member = match kind {
            Kind::OriginGroup => "originGroup",
            Kind::RuleSet => "ruleSets",
            Kind::CustomDomain => "customDomains",
            _ => return Ok(()),
        };
        let used = self
            .below(ctx, Kind::Route, &profile_of(id))
            .into_iter()
            .find(|r| {
                let value = &r.body["properties"][member];
                value["id"]
                    .as_str()
                    .into_iter()
                    .chain(refs(value))
                    .any(|t| t.eq_ignore_ascii_case(id))
            });
        match used {
            Some(route) => Err(bad_request(format!(
                "'{}' cannot be deleted while route '{}' uses it.",
                last(id),
                last(&route.id)
            ))),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_ids() {
        let route = "/subscriptions/s/resourceGroups/g/providers/Microsoft.Cdn/profiles/P/afdEndpoints/e/routes/r";
        assert_eq!(
            profile_of(route),
            "/subscriptions/s/resourcegroups/g/providers/microsoft.cdn/profiles/p"
        );
        assert_eq!(profile_of("/x/profiles/p"), "/x/profiles/p");
    }
}
