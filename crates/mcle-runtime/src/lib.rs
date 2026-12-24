#![forbid(unsafe_code)]

pub mod container;
pub mod http;
mod inspect;
mod process;
mod redact;
pub mod zip;

use bytes::Bytes;
use mcle_sdk::traits::FunctionSpec;
use mcle_sdk::{CloudError, FunctionRuntime, Host, RequestContext};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

pub use inspect::Origin;
pub use process::ProcessRuntime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FunctionsMode {
    Auto,
    Container,
    Process,
    Mock,
}

impl FunctionsMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "container" => Some(Self::Container),
            "process" => Some(Self::Process),
            "mock" => Some(Self::Mock),
            _ => None,
        }
    }

    pub fn resolve(self, container_available: bool) -> Self {
        match self {
            Self::Auto if container_available => Self::Container,
            Self::Auto => Self::Process,
            m => m,
        }
    }
}

#[derive(Debug, Default)]
pub struct MockRuntime {
    canned: RwLock<HashMap<String, Bytes>>,
}

impl MockRuntime {
    pub fn set_response(&self, function: &str, body: Bytes) {
        if let Ok(mut g) = self.canned.write() {
            g.insert(function.to_string(), body);
        }
    }
}

#[async_trait::async_trait]
impl FunctionRuntime for MockRuntime {
    fn name(&self) -> &'static str {
        "mock"
    }
    fn available(&self) -> bool {
        true
    }
    async fn invoke(&self, f: &FunctionSpec, payload: Bytes) -> Result<Bytes, CloudError> {
        Ok(self
            .canned
            .read()
            .ok()
            .and_then(|g| g.get(&f.name).cloned())
            .unwrap_or(payload))
    }
}

/// How a shim calls user code: the Lambda handler contract, an HTTP function in the
/// Functions Framework or Azure Functions programming models, or an OpenWhisk-style action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Flavor {
    #[default]
    Lambda,
    Gcf,
    Azure,
    OpenWhisk,
}

impl Flavor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lambda => "lambda",
            Self::Gcf => "gcf",
            Self::Azure => "azure",
            Self::OpenWhisk => "ow",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Invocation {
    /// Pool key: workers are reused across invocations with the same key and configuration.
    pub function: String,
    pub arn: String,
    pub request_id: String,
    pub runtime: String,
    pub handler: String,
    pub flavor: Flavor,
    /// A zip archive, or empty when the code is given as `files`.
    pub code: Bytes,
    pub files: Vec<(String, Bytes)>,
    pub env: BTreeMap<String, String>,
    pub timeout: Duration,
    pub payload: Bytes,
    pub client_context: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FnError {
    pub kind: String,
    pub message: String,
}

impl FnError {
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        FnError {
            kind: kind.into(),
            message: message.into(),
        }
    }
    fn internal(message: impl Into<String>) -> Self {
        Self::new("Runtime.Unknown", message)
    }
}

#[derive(Clone, Debug)]
pub struct Outcome {
    pub request_id: String,
    pub payload: Bytes,
    /// Error type when the function failed; `payload` then holds the error document.
    pub error: Option<String>,
    pub logs: String,
    pub duration: Duration,
}

impl Outcome {
    fn ok(request_id: String, payload: Bytes, logs: String, start: Instant) -> Self {
        Outcome {
            request_id,
            payload,
            error: None,
            logs,
            duration: start.elapsed(),
        }
    }

    fn handled_error(request_id: String, body: Bytes, logs: String, start: Instant) -> Self {
        let kind = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["errorType"].as_str().map(str::to_string))
            .unwrap_or_else(|| "Unhandled".into());
        Outcome {
            request_id,
            payload: body,
            error: Some(kind),
            logs,
            duration: start.elapsed(),
        }
    }

    fn init_error(request_id: String, body: Bytes, logs: String, start: Instant) -> Self {
        Self::handled_error(request_id, body, logs, start)
    }

    fn failed(request_id: String, e: FnError, logs: String, start: Instant) -> Self {
        let body = json!({"errorMessage": e.message, "errorType": e.kind});
        Outcome {
            request_id,
            payload: Bytes::from(body.to_string()),
            error: Some(e.kind),
            logs,
            duration: start.elapsed(),
        }
    }
}

/// Builds the invocation for a function a facade owns: `(context, reference, payload)`, where
/// the reference is whatever the kind names functions by (an ARN, a URL ID).
pub type TargetResolver = dyn Fn(&RequestContext, &str, Bytes) -> Option<Invocation> + Send + Sync;

/// The function host every compute facade of one instance invokes through.
pub struct Functions {
    pub mode: FunctionsMode,
    pub mock: MockRuntime,
    process: ProcessRuntime,
    targets: RwLock<HashMap<String, Arc<TargetResolver>>>,
    history: inspect::History,
}

impl Functions {
    /// The function host of `host`'s instance, configured from the environment on first use.
    pub fn of(host: &Host) -> Arc<Functions> {
        host.extension(|| {
            let mode = std::env::var("MCLE_FUNCTIONS")
                .ok()
                .and_then(|m| FunctionsMode::parse(&m))
                .unwrap_or(FunctionsMode::Auto)
                // No container backend is wired yet; images run through the mock runtime.
                .resolve(false);
            Functions {
                mode,
                mock: MockRuntime::default(),
                process: ProcessRuntime::default(),
                targets: RwLock::default(),
                history: Default::default(),
            }
        })
    }

    pub async fn invoke(&self, inv: &Invocation) -> Outcome {
        if self.mode == FunctionsMode::Mock {
            let spec = FunctionSpec {
                name: inv.function.clone(),
                ..Default::default()
            };
            let start = Instant::now();
            let body = self
                .mock
                .invoke(&spec, inv.payload.clone())
                .await
                .unwrap_or_default();
            return Outcome::ok(inv.request_id.clone(), body, String::new(), start);
        }
        self.process.invoke(inv).await
    }

    /// Lets other facades invoke functions of `kind` (`aws:lambda`) without depending on the
    /// facade that owns them. A later registration for the same kind replaces the earlier one.
    pub fn register_target(&self, kind: &str, resolver: Arc<TargetResolver>) {
        if let Ok(mut t) = self.targets.write() {
            t.insert(kind.to_string(), resolver);
        }
    }

    /// Invokes the function `reference` names under `kind`, or `None` when there is none.
    pub async fn invoke_target(
        &self,
        kind: &str,
        ctx: &RequestContext,
        reference: &str,
        payload: Bytes,
    ) -> Option<Outcome> {
        let resolver = self.targets.read().ok()?.get(kind)?.clone();
        let inv = resolver(ctx, reference, payload)?;
        Some(self.invoke(&inv).await)
    }

    /// Stops warm workers after a function's code or configuration changes or it is deleted.
    pub fn evict(&self, prefix: &str) {
        self.process.evict(prefix);
    }

    /// Stops all warm workers and drops the target resolvers, when the instance stops.
    pub async fn shutdown(&self) {
        if let Ok(mut t) = self.targets.write() {
            t.clear();
        }
        self.process.stop().await;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn resolve_modes() {
        assert_eq!(FunctionsMode::Auto.resolve(false), FunctionsMode::Process);
        assert_eq!(FunctionsMode::Auto.resolve(true), FunctionsMode::Container);
        assert_eq!(FunctionsMode::Mock.resolve(true), FunctionsMode::Mock);
    }

    #[tokio::test]
    async fn mock_echoes_or_cans() {
        let rt = MockRuntime::default();
        let f = FunctionSpec {
            name: "f".into(),
            ..Default::default()
        };
        assert_eq!(
            rt.invoke(&f, Bytes::from_static(b"hi")).await.unwrap(),
            Bytes::from_static(b"hi")
        );
        rt.set_response("f", Bytes::from_static(b"canned"));
        assert_eq!(
            rt.invoke(&f, Bytes::new()).await.unwrap(),
            Bytes::from_static(b"canned")
        );
    }
}
