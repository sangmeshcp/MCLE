#![forbid(unsafe_code)]

pub mod container;
#[cfg(unix)]
mod fnproto;
pub mod http;
mod inspect;
mod launch;
mod net;
mod process;
mod redact;
pub mod zip;

use bytes::Bytes;
use mcle_sdk::traits::{FunctionSpec, ImageRef};
use mcle_sdk::{CloudError, FunctionRuntime, Host, RequestContext};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

pub use inspect::Origin;
pub use launch::{image_variable, Containers, AZURE_HOST_WORKERS};
pub use net::ContainerHost;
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
    /// Zero takes the smallest size.
    pub memory_mb: u32,
    /// The container image the function runs from, in place of code.
    pub image: Option<FunctionImage>,
}

/// A function deployed as a container image.
#[derive(Clone, Debug, Default)]
pub struct FunctionImage {
    pub image: ImageRef,
    /// Empty keeps the image's own.
    pub entrypoint: Vec<String>,
    pub command: Vec<String>,
    pub working_dir: Option<String>,
    pub protocol: ImageProtocol,
}

/// What an image speaks to be invoked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ImageProtocol {
    /// The Lambda Runtime API.
    #[default]
    RuntimeApi,
    /// Fn's HTTP over a Unix socket; the invocation is sent with this content type.
    Fn { content_type: String },
}

impl FunctionImage {
    fn content_type(&self) -> Option<String> {
        match &self.protocol {
            ImageProtocol::Fn { content_type } => Some(content_type.clone()),
            ImageProtocol::RuntimeApi => None,
        }
    }

    fn digest_input(&self, memory_mb: u32) -> String {
        format!(
            "{:?}",
            (
                &self.image.reference,
                &self.entrypoint,
                &self.command,
                &self.working_dir,
                memory_mb
            )
        )
    }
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

/// How an injected fault ends an invocation, which then never runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvokeFault {
    Timeout,
    Throttle,
}

/// Asked before each invocation; the fault and the delay before it takes effect.
pub type FaultHook = dyn Fn(&Invocation) -> Option<(InvokeFault, Duration)> + Send + Sync;

/// The function host every compute facade of one instance invokes through.
pub struct Functions {
    pub mode: FunctionsMode,
    pub mock: MockRuntime,
    process: ProcessRuntime,
    containers: Option<Containers>,
    targets: RwLock<HashMap<String, Arc<TargetResolver>>>,
    history: inspect::History,
    faults: std::sync::OnceLock<Box<FaultHook>>,
}

fn mode_of(setting: Option<String>) -> FunctionsMode {
    setting
        .and_then(|m| FunctionsMode::parse(&m))
        .unwrap_or(FunctionsMode::Auto)
}

/// Where an invocation runs.
enum Route<'a> {
    Process,
    Container(&'a Containers),
    Unavailable(String),
}

impl Functions {
    /// The function host of `host`'s instance, configured from the environment on first use.
    pub fn of(host: &Host) -> Arc<Functions> {
        host.extension(|| {
            let get = |k: &str| std::env::var(k).ok();
            // The CLI refuses a bad setting at start; an embedded instance runs without
            // containers instead.
            Functions::from_env(get).unwrap_or_else(|e| {
                tracing::warn!("function containers are off: {e}");
                Functions::process_only(mode_of(get("MCLE_FUNCTIONS")))
            })
        })
    }

    /// Sets the function host of `host`'s instance; false if it already had one.
    pub fn install(host: &Host, functions: Functions) -> bool {
        let mut installed = false;
        host.extension(|| {
            installed = true;
            functions
        });
        installed
    }

    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Result<Functions, String> {
        let mut f = Functions::process_only(mode_of(get("MCLE_FUNCTIONS")));
        f.containers = Containers::from_env(get)?;
        Ok(f)
    }

    fn process_only(mode: FunctionsMode) -> Functions {
        Functions {
            mode,
            mock: MockRuntime::default(),
            process: ProcessRuntime::default(),
            containers: None,
            targets: RwLock::default(),
            history: Default::default(),
            faults: Default::default(),
        }
    }

    /// Whether function code runs: not with `--functions mock` or `process`.
    pub fn may_use_containers(&self) -> bool {
        matches!(self.mode, FunctionsMode::Auto | FunctionsMode::Container)
    }

    /// The directory the zip of `inv` is extracted to, for a container to mount.
    pub fn code_dir(&self, inv: &Invocation) -> Result<std::path::PathBuf, String> {
        self.process.code_dir(inv)
    }

    /// The container settings, when `--sidecars` is on.
    pub fn containers(&self) -> Option<&Containers> {
        self.containers.as_ref()
    }

    /// Why an image function cannot run here, for a facade to answer with its native error.
    pub fn image_unavailable(&self, inv: &Invocation) -> Option<String> {
        match self.route(inv) {
            Route::Unavailable(why) if inv.image.is_some() => Some(why),
            _ => None,
        }
    }

    fn route(&self, inv: &Invocation) -> Route<'_> {
        let containers = self
            .containers
            .as_ref()
            .filter(|_| self.mode != FunctionsMode::Process);
        if self.mode == FunctionsMode::Mock {
            return Route::Process;
        }
        if inv.image.is_some() {
            return match containers {
                Some(c) => Route::Container(c),
                None if self.containers.is_some() => Route::Unavailable(
                    "This function runs from a container image, which --functions process \
                     does not run. Use --functions auto or container."
                        .into(),
                ),
                None => Route::Unavailable(
                    "This function runs from a container image. Start MCLE with \
                     --sidecars <docker|podman> (MCLE_SIDECARS) to run it."
                        .into(),
                ),
            };
        }
        match containers {
            // Only Lambda's zip runtimes have images to run in.
            Some(c) if inv.flavor == Flavor::Lambda => {
                let forced = self.mode == FunctionsMode::Container;
                if !forced && launch::host_can_run(&inv.runtime) {
                    Route::Process
                } else if c.runtime_image(&inv.runtime).is_some() {
                    Route::Container(c)
                } else {
                    Route::Unavailable(format!(
                        "The runtime {} needs a container image. Name one in {}. AWS's \
                         Lambda base images are used unless MCLE_RUNTIME_IMAGES=none is set.",
                        inv.runtime,
                        launch::image_variable(&inv.runtime)
                    ))
                }
            }
            _ => Route::Process,
        }
    }

    /// Sets who decides injected faults. Only the first call takes effect.
    pub fn set_fault_hook(&self, hook: Box<FaultHook>) {
        let _ = self.faults.set(hook);
    }

    pub async fn invoke(&self, inv: &Invocation) -> Outcome {
        if let Some((fault, delay)) = self.faults.get().and_then(|h| h(inv)) {
            let start = Instant::now();
            tokio::time::sleep(delay).await;
            let error = match fault {
                InvokeFault::Timeout => {
                    let secs = inv.timeout.as_secs_f64();
                    let msg = format!("Task timed out after {secs:.2} seconds");
                    FnError::new("Sandbox.Timedout", msg)
                }
                InvokeFault::Throttle => FnError::new("TooManyRequestsException", "Rate Exceeded."),
            };
            return Outcome::failed(inv.request_id.clone(), error, String::new(), start);
        }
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
        match self.route(inv) {
            Route::Process => self.process.invoke(inv).await,
            Route::Container(c) => {
                let launcher = launch::ContainerLauncher {
                    containers: c,
                    runtime: &self.process,
                };
                self.process.invoke_with(&launcher, inv).await
            }
            Route::Unavailable(why) => Outcome::failed(
                inv.request_id.clone(),
                FnError::new("Runtime.InvalidRuntime", why),
                String::new(),
                Instant::now(),
            ),
        }
    }

    /// Where the gateway serves, so containers can be given an address that reaches it.
    pub fn serving(&self, gateway: SocketAddr, public_base_url: &str) {
        if let Some(c) = &self.containers {
            c.host().serving(gateway, public_base_url);
        }
    }

    /// Removes the containers and networks a process that no longer runs left behind.
    pub async fn reap_orphans(&self) -> Result<(), String> {
        match &self.containers {
            Some(c) => c.host().reap_orphans().await,
            None => Ok(()),
        }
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
        if let Some(c) = &self.containers {
            c.host().shutdown().await;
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
