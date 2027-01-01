//! Load balancer policies. They are stored and attached as asked, and change nothing.

use crate::{error, invalid, list, number, required, strings, truthy, Elb};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

const SAMPLE: &str = "ELBSecurityPolicy-2016-08";
const APP_COOKIE: &str = "AppCookieStickinessPolicyType";
const LB_COOKIE: &str = "LBCookieStickinessPolicyType";

/// Each policy type with its attributes: name, type, cardinality.
/// Name, type and cardinality.
type Attribute = (&'static str, &'static str, &'static str);

const TYPES: [(&str, &[Attribute]); 6] = [
    (APP_COOKIE, &[("CookieName", "String", "ONE")]),
    (
        LB_COOKIE,
        &[("CookieExpirationPeriod", "Long", "ZERO_OR_ONE")],
    ),
    (
        "ProxyProtocolPolicyType",
        &[("ProxyProtocol", "Boolean", "ONE")],
    ),
    ("PublicKeyPolicyType", &[("PublicKey", "String", "ONE")]),
    (
        "BackendServerAuthenticationPolicyType",
        &[("PublicKeyPolicyName", "PolicyName", "ONE_OR_MORE")],
    ),
    (
        "SSLNegotiationPolicyType",
        &[
            ("Reference-Security-Policy", "String", "ZERO_OR_ONE"),
            ("Server-Defined-Cipher-Order", "Boolean", "ZERO_OR_ONE"),
            ("Protocol-TLSv1", "Boolean", "ZERO_OR_ONE"),
            ("Protocol-TLSv1.1", "Boolean", "ZERO_OR_ONE"),
            ("Protocol-TLSv1.2", "Boolean", "ZERO_OR_ONE"),
        ],
    ),
];

fn not_found(name: &str) -> CloudError {
    error("PolicyNotFound", format!("There is no policy named {name}"))
}

/// The `Policies` member of a load balancer description.
pub(crate) fn summary(balancer: &Value) -> Value {
    let (mut app, mut cookie, mut other) = (Vec::new(), Vec::new(), Vec::new());
    for p in list(&balancer["_policies"]) {
        let attribute = |name: &str| {
            list(&p["PolicyAttributeDescriptions"])
                .into_iter()
                .find(|a| a["AttributeName"] == name)
                .map(|a| a["AttributeValue"].clone())
        };
        match p["PolicyTypeName"].as_str() {
            Some(APP_COOKIE) => app.push(
                json!({"PolicyName": p["PolicyName"], "CookieName": attribute("CookieName")}),
            ),
            Some(LB_COOKIE) => {
                let mut v = json!({"PolicyName": p["PolicyName"]});
                if let Some(period) = attribute("CookieExpirationPeriod") {
                    v["CookieExpirationPeriod"] = period;
                }
                cookie.push(v);
            }
            _ => other.push(p["PolicyName"].clone()),
        }
    }
    json!({"AppCookieStickinessPolicies": app, "LBCookieStickinessPolicies": cookie,
        "OtherPolicies": other})
}

fn sample() -> Value {
    json!({"PolicyName": SAMPLE, "PolicyTypeName": "SSLNegotiationPolicyType",
    "PolicyAttributeDescriptions": [
        {"AttributeName": "Reference-Security-Policy", "AttributeValue": SAMPLE},
        {"AttributeName": "Protocol-TLSv1.2", "AttributeValue": "true"},
    ]})
}

impl Elb {
    fn add_policy(
        &self,
        ctx: &RequestContext,
        b: &Value,
        kind: &str,
        attributes: Vec<(String, String)>,
    ) -> Result<Value, CloudError> {
        let rec = self.named(ctx, b)?;
        let name = required(b, "PolicyName")?;
        let (_, known) = TYPES.iter().find(|t| t.0 == kind).ok_or_else(|| {
            error(
                "PolicyTypeNotFound",
                format!("There is no policy type {kind}"),
            )
        })?;
        if let Some((a, _)) = attributes
            .iter()
            .find(|(a, _)| !known.iter().any(|k| k.0 == a))
        {
            return Err(error(
                "InvalidConfigurationRequest",
                format!("{kind} has no attribute {a}"),
            ));
        }
        if let Some(missing) = known
            .iter()
            .find(|k| k.2.starts_with("ONE") && !attributes.iter().any(|(a, _)| a == k.0))
        {
            return Err(error(
                "InvalidConfigurationRequest",
                format!("{kind} needs the attribute {}", missing.0),
            ));
        }
        let mut body = rec.body.clone();
        let mut held = list(&body["_policies"]);
        if held.iter().any(|p| p["PolicyName"] == name) {
            return Err(error("DuplicatePolicyName", "The policy name is taken"));
        }
        let attributes: Vec<Value> = attributes
            .into_iter()
            .map(|(n, v)| json!({"AttributeName": n, "AttributeValue": v}))
            .collect();
        held.push(json!({"PolicyName": name, "PolicyTypeName": kind,
            "PolicyAttributeDescriptions": attributes}));
        body["_policies"] = json!(held);
        self.save(ctx, rec, body)?;
        Ok(json!({}))
    }

    /// Replaces the policies of a listener (`listener`) or of a backend port.
    fn assign(&self, ctx: &RequestContext, listener: bool, b: &Value) -> Result<Value, CloudError> {
        let rec = self.named(ctx, b)?;
        let mut body = rec.body.clone();
        let names = strings(&b["PolicyNames"]);
        let held = list(&body["_policies"]);
        if let Some(missing) = names
            .iter()
            .find(|n| !held.iter().any(|p| p["PolicyName"] == n.as_str()))
        {
            return Err(not_found(missing));
        }
        if listener {
            let port = number(&b["LoadBalancerPort"]);
            let found = body["_listeners"]
                .as_array_mut()
                .into_iter()
                .flatten()
                .find(|l| l["LoadBalancerPort"].as_u64() == port)
                .ok_or_else(|| error("ListenerNotFound", "No listener uses the port"))?;
            found["_policies"] = json!(names);
        } else {
            let port = number(&b["InstancePort"]).ok_or_else(|| invalid("InstancePort"))?;
            let mut servers = list(&body["BackendServerDescriptions"]);
            servers.retain(|s| s["InstancePort"].as_u64() != Some(port));
            if !names.is_empty() {
                servers.push(json!({"InstancePort": port, "PolicyNames": names}));
            }
            body["BackendServerDescriptions"] = json!(servers);
        }
        self.save(ctx, rec, body)?;
        Ok(json!({}))
    }

    fn change_attributes(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let rec = self.named(ctx, b)?;
        let given = &b["LoadBalancerAttributes"];
        let bad = |m: &str| error("InvalidConfigurationRequest", m);
        let mut body = rec.body.clone();
        let mut held = attributes_of(&body);
        if let Some(v) = given["CrossZoneLoadBalancing"].get("Enabled") {
            held["CrossZoneLoadBalancing"] = json!({"Enabled": truthy(v)});
        }
        if !given["AccessLog"].is_null() {
            let log = &given["AccessLog"];
            let enabled = truthy(&log["Enabled"]);
            let mut out = json!({ "Enabled": enabled });
            if enabled {
                if log["S3BucketName"].as_str().is_none_or(str::is_empty) {
                    return Err(bad("An access log needs an S3 bucket"));
                }
                let interval = match &log["EmitInterval"] {
                    Value::Null => 60,
                    v => number(v)
                        .filter(|n| matches!(n, 5 | 60))
                        .ok_or_else(|| bad("EmitInterval is 5 or 60"))?,
                };
                out["S3BucketName"] = log["S3BucketName"].clone();
                out["S3BucketPrefix"] = json!(log["S3BucketPrefix"].as_str().unwrap_or_default());
                out["EmitInterval"] = json!(interval);
            }
            held["AccessLog"] = out;
        }
        if !given["ConnectionDraining"].is_null() {
            let drain = &given["ConnectionDraining"];
            let timeout = match &drain["Timeout"] {
                Value::Null => 300,
                v => number(v)
                    .filter(|n| (1..=3600).contains(n))
                    .ok_or_else(|| bad("The draining timeout is 1 to 3600 seconds"))?,
            };
            held["ConnectionDraining"] =
                json!({"Enabled": truthy(&drain["Enabled"]), "Timeout": timeout});
        }
        if let Some(v) = given["ConnectionSettings"].get("IdleTimeout") {
            let idle = number(v)
                .filter(|n| (1..=4000).contains(n))
                .ok_or_else(|| bad("IdleTimeout is 1 to 4000 seconds"))?;
            held["ConnectionSettings"] = json!({ "IdleTimeout": idle });
        }
        let mut extra = list(&held["AdditionalAttributes"]);
        for a in list(&given["AdditionalAttributes"]) {
            if a["Key"] != "elb.http.desyncmitigationmode"
                || !matches!(
                    a["Value"].as_str(),
                    Some("monitor" | "defensive" | "strictest")
                )
            {
                return Err(bad("Unknown additional attribute"));
            }
            extra.retain(|x| x["Key"] != a["Key"]);
            extra.push(a);
        }
        held["AdditionalAttributes"] = json!(extra);
        body["_attributes"] = held.clone();
        let name = rec.name.clone();
        self.save(ctx, rec, body)?;
        Ok(json!({"LoadBalancerName": name, "LoadBalancerAttributes": held}))
    }

    /// Policy and attribute operations.
    pub(crate) fn policy_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        Ok(match op {
            "CreateAppCookieStickinessPolicy" => {
                let cookie = required(b, "CookieName")?.to_string();
                self.add_policy(ctx, b, APP_COOKIE, vec![("CookieName".into(), cookie)])?
            }
            "CreateLBCookieStickinessPolicy" => {
                let attributes = number(&b["CookieExpirationPeriod"])
                    .map(|p| ("CookieExpirationPeriod".to_string(), p.to_string()))
                    .into_iter()
                    .collect();
                self.add_policy(ctx, b, LB_COOKIE, attributes)?
            }
            "CreateLoadBalancerPolicy" => {
                let attributes = list(&b["PolicyAttributes"])
                    .iter()
                    .map(|a| {
                        (
                            a["AttributeName"].as_str().unwrap_or_default().to_string(),
                            a["AttributeValue"].as_str().unwrap_or_default().to_string(),
                        )
                    })
                    .collect();
                self.add_policy(ctx, b, required(b, "PolicyTypeName")?, attributes)?
            }
            "DeleteLoadBalancerPolicy" => {
                let rec = self.named(ctx, b)?;
                let name = required(b, "PolicyName")?;
                let mut body = rec.body.clone();
                let used = list(&body["_listeners"])
                    .iter()
                    .map(|l| strings(&l["_policies"]))
                    .chain(
                        list(&body["BackendServerDescriptions"])
                            .iter()
                            .map(|s| strings(&s["PolicyNames"])),
                    )
                    .any(|names| names.iter().any(|p| p == name));
                if used {
                    return Err(error("InvalidConfigurationRequest", "The policy is in use"));
                }
                let mut held = list(&body["_policies"]);
                held.retain(|p| p["PolicyName"] != name);
                body["_policies"] = json!(held);
                self.save(ctx, rec, body)?;
                json!({})
            }
            "DescribeLoadBalancerPolicies" => {
                let names = strings(&b["PolicyNames"]);
                let held = match b["LoadBalancerName"].as_str() {
                    Some(n) => list(&self.balancer(ctx, n)?.body["_policies"]),
                    None => vec![sample()],
                };
                if let Some(missing) = names
                    .iter()
                    .find(|n| !held.iter().any(|p| p["PolicyName"] == n.as_str()))
                {
                    return Err(not_found(missing));
                }
                let found: Vec<Value> = held
                    .into_iter()
                    .filter(|p| {
                        names.is_empty() || names.iter().any(|n| p["PolicyName"] == n.as_str())
                    })
                    .collect();
                json!({ "PolicyDescriptions": found })
            }
            "DescribeLoadBalancerPolicyTypes" => {
                let names = strings(&b["PolicyTypeNames"]);
                if let Some(unknown) = names.iter().find(|n| !TYPES.iter().any(|t| t.0 == *n)) {
                    return Err(error(
                        "PolicyTypeNotFound",
                        format!("There is no policy type {unknown}"),
                    ));
                }
                let found: Vec<Value> = TYPES
                    .iter()
                    .filter(|t| names.is_empty() || names.iter().any(|n| n == t.0))
                    .map(|(name, attributes)| {
                        let attributes: Vec<Value> = attributes
                            .iter()
                            .map(|(n, kind, cardinality)| {
                                json!({"AttributeName": n, "AttributeType": kind,
                                    "Cardinality": cardinality})
                            })
                            .collect();
                        json!({"PolicyTypeName": name, "PolicyAttributeTypeDescriptions": attributes})
                    })
                    .collect();
                json!({ "PolicyTypeDescriptions": found })
            }
            "SetLoadBalancerPoliciesOfListener" => self.assign(ctx, true, b)?,
            "SetLoadBalancerPoliciesForBackendServer" => self.assign(ctx, false, b)?,
            "ModifyLoadBalancerAttributes" => self.change_attributes(ctx, b)?,
            "DescribeLoadBalancerAttributes" => {
                json!({"LoadBalancerAttributes": attributes_of(&self.named(ctx, b)?.body)})
            }
            other => return Err(CloudError::internal(format!("unhandled operation {other}"))),
        })
    }
}

fn attributes_of(balancer: &Value) -> Value {
    match &balancer["_attributes"] {
        Value::Null => json!({
            "CrossZoneLoadBalancing": {"Enabled": false},
            "AccessLog": {"Enabled": false},
            "ConnectionDraining": {"Enabled": false, "Timeout": 300},
            "ConnectionSettings": {"IdleTimeout": 60},
            "AdditionalAttributes": [],
        }),
        held => held.clone(),
    }
}
