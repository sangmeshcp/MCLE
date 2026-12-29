use mcle_sdk::util::glob_match;
use mcle_sdk::CloudError;
use serde::{Deserialize, Serialize};
use std::sync::RwLock;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FaultError {
    pub code: String,
    #[serde(default = "default_status")]
    pub status: u16,
    #[serde(default)]
    pub message: String,
}

fn default_status() -> u16 {
    500
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FaultRule {
    #[serde(default)]
    pub cloud: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub op: Option<String>,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub principal: Option<String>,
    #[serde(default)]
    pub error: Option<FaultError>,
    #[serde(default)]
    pub latency_ms: u64,
    #[serde(default)]
    pub times: Option<u32>,
    /// The long-running operation the call starts ends `Failed` with this error.
    #[serde(default)]
    pub lro_error: Option<FaultError>,
    /// Close the connection without answering.
    #[serde(default)]
    pub reset: bool,
    #[serde(default)]
    pub truncate_page: Option<TruncatePage>,
    /// The Kafka broker drops the connection; such a rule matches Kafka requests only.
    #[serde(default)]
    pub broker_down: bool,
    /// Function invocations fail this way; such a rule matches the function runtime only.
    #[serde(default)]
    pub function: Option<FunctionFault>,
}

/// Lowers the page size a list request asks for, so the service returns a short page and its
/// own continuation token.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TruncatePage {
    /// The request's page-size parameter, e.g. `MaxResults`, `max-keys` or `pageSize`.
    pub param: String,
    #[serde(default = "one")]
    pub size: u32,
}

fn one() -> u32 {
    1
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FunctionFault {
    Timeout,
    Throttle,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FaultAction {
    pub error: Option<CloudError>,
    pub latency_ms: u64,
    pub lro_error: Option<CloudError>,
    pub reset: bool,
    pub truncate_page: Option<TruncatePage>,
    pub function: Option<FunctionFault>,
    pub label: String,
}

#[derive(Clone, Copy, Debug)]
pub struct FaultKey<'a> {
    pub cloud: &'a str,
    pub service: &'a str,
    pub op: &'a str,
    pub resource: &'a str,
    pub principal: &'a str,
}

#[derive(Debug, Default)]
pub struct FaultSet {
    rules: RwLock<Vec<FaultRule>>,
}

fn m(p: &Option<String>, v: &str) -> bool {
    p.as_ref().is_none_or(|p| glob_match(p, v))
}

impl FaultSet {
    pub fn set(&self, rules: Vec<FaultRule>) {
        if let Ok(mut g) = self.rules.write() {
            *g = rules;
        }
    }
    pub fn add(&self, rules: Vec<FaultRule>) {
        if let Ok(mut g) = self.rules.write() {
            g.extend(rules);
        }
    }
    pub fn list(&self) -> Vec<FaultRule> {
        self.rules.read().map(|g| g.clone()).unwrap_or_default()
    }
    /// The first rule for a request through the gateway.
    pub fn check(&self, k: FaultKey<'_>) -> Option<FaultAction> {
        self.first(k, |r| !r.broker_down && r.function.is_none())
    }

    /// The first `broker_down` rule.
    pub fn check_broker(&self, k: FaultKey<'_>) -> Option<FaultAction> {
        self.first(k, |r| r.broker_down)
    }

    /// The first `function` rule.
    pub fn check_function(&self, k: FaultKey<'_>) -> Option<FaultAction> {
        self.first(k, |r| r.function.is_some())
    }

    fn first(&self, k: FaultKey<'_>, kind: fn(&FaultRule) -> bool) -> Option<FaultAction> {
        let mut g = self.rules.write().ok()?;
        let idx = g.iter().position(|r| {
            kind(r)
                && r.times != Some(0)
                && m(&r.cloud, k.cloud)
                && m(&r.service, k.service)
                && m(&r.op, k.op)
                && m(&r.resource, k.resource)
                && m(&r.principal, k.principal)
        })?;
        let r = &mut g[idx];
        if let Some(t) = r.times.as_mut() {
            *t -= 1;
        }
        Some(FaultAction {
            error: r.error.as_ref().map(cloud_error),
            latency_ms: r.latency_ms,
            lro_error: r.lro_error.as_ref().map(cloud_error),
            reset: r.reset,
            truncate_page: r.truncate_page.clone(),
            function: r.function,
            label: format!(
                "{}/{}/{}",
                r.cloud.as_deref().unwrap_or("*"),
                r.service.as_deref().unwrap_or("*"),
                r.op.as_deref().unwrap_or("*")
            ),
        })
    }
}

fn cloud_error(e: &FaultError) -> CloudError {
    let kind = match e.status {
        429 => mcle_sdk::error::ErrorKind::Throttled,
        403 => mcle_sdk::error::ErrorKind::AccessDenied,
        404 => mcle_sdk::error::ErrorKind::NotFound,
        400 => mcle_sdk::error::ErrorKind::InvalidArgument,
        409 => mcle_sdk::error::ErrorKind::Conflict,
        _ => mcle_sdk::error::ErrorKind::Internal,
    };
    let msg = if e.message.is_empty() {
        format!("MCLE injected fault: {}", e.code)
    } else {
        e.message.clone()
    };
    CloudError::new(kind, msg)
        .with_code(e.code.clone())
        .with_status(e.status)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn match_and_consume() {
        let f = FaultSet::default();
        f.set(vec![FaultRule {
            cloud: Some("aws".into()),
            op: Some("Get*".into()),
            error: Some(FaultError {
                code: "ThrottlingException".into(),
                status: 429,
                message: String::new(),
            }),
            times: Some(1),
            ..Default::default()
        }]);
        let k = FaultKey {
            cloud: "aws",
            service: "s",
            op: "GetSecretValue",
            resource: "",
            principal: "",
        };
        let a = f.check(k).unwrap();
        assert_eq!(a.error.unwrap().http_status, 429);
        assert!(f.check(k).is_none());
        let k2 = FaultKey { op: "PutX", ..k };
        assert!(f.check(k2).is_none());
    }

    #[test]
    fn broker_and_function_rules_leave_requests_alone() {
        let f = FaultSet::default();
        f.set(vec![
            FaultRule {
                broker_down: true,
                ..Default::default()
            },
            FaultRule {
                function: Some(FunctionFault::Timeout),
                ..Default::default()
            },
        ]);
        let k = FaultKey {
            cloud: "aws",
            service: "s",
            op: "Get",
            resource: "",
            principal: "",
        };
        assert!(f.check(k).is_none());
        assert!(f.check_broker(k).is_some());
        assert_eq!(
            f.check_function(k).and_then(|a| a.function),
            Some(FunctionFault::Timeout)
        );
    }
}
