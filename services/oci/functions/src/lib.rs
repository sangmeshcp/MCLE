#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use bytes::Bytes;
use mcle_cloud_oci::ocid::{defaults, Kind, Ocids};
use mcle_engine_pubsub::relay;
use mcle_engine_registry::RegistryEngine;
use mcle_runtime::{
    Flavor, FunctionImage, Functions as RuntimeFunctions, FunctionsMode, ImageProtocol, Invocation,
};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::inspect::InspectedInvocation;
use mcle_sdk::traits::{ImageRef, RegistryAuth};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use mcle_sdk::{CloudId, Inspector, SandboxId};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

const APP: usize = 0;
const FUNCTION: usize = 1;

/// Core subnets, which an application's functions run in.
static SUBNET: Kind = Kind::new("Subnet", "Subnets", "subnetId", "subnet", "AVAILABLE");

static KINDS: [Kind; 2] = [
    Kind::new(
        "Application",
        "Applications",
        "applicationId",
        "fnapp",
        "ACTIVE",
    )
    .with_entity("application")
    .with_tombstone("DELETED"),
    Kind::new("Function", "Functions", "functionId", "fnfunc", "ACTIVE")
        .with_entity("function")
        .with_tombstone("DELETED"),
];

/// Functions: applications and the functions deployed in them.
pub struct Functions {
    ocids: Ocids,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let functions = Arc::new(Functions {
        ocids: Ocids::new(host),
        host: host.clone(),
    });
    // Notifications invokes its function subscribers through the bus, which belongs to the
    // host the facade holds, so the facade is held weakly.
    let handler = Arc::downgrade(&functions);
    relay::on(
        host,
        "functions",
        "oci:functions:Invoke",
        move |ctx, message| {
            if let Some(functions) = handler.upgrade() {
                functions.invoke_detached(ctx, message);
            }
            Ok(())
        },
    );
    functions
}

fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    match kind.noun {
        "Application" => defaults(
            b,
            json!({"config": {}, "networkSecurityGroupIds": [], "syslogUrl": null, "traceConfig": {"isEnabled": false, "domainId": null}, "imagePolicyConfig": {"isPolicyEnabled": false, "keyDetails": []}, "shape": "GENERIC_X86", "securityAttributes": {}}),
        ),
        "Function" => defaults(
            b,
            json!({"config": {}, "memoryInMBs": 128, "timeoutInSeconds": 30, "traceConfig": {"isEnabled": false}, "provisionedConcurrencyConfig": {"strategy": "NONE"}, "sourceDetails": null, "detachedModeTimeoutInSeconds": null, "successDestination": null, "failureDestination": null}),
        ),
        _ => {}
    }
    Ok(())
}

fn data_url(r: &str) -> Option<Vec<u8>> {
    let rest = r.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    if meta.ends_with(";base64") {
        B64.decode(data.trim()).ok()
    } else {
        Some(data.as_bytes().to_vec())
    }
}

fn pool_key(ctx: &RequestContext, function_id: &str) -> String {
    format!("{}|oci-functions|{function_id}", ctx.sandbox.0)
}

/// Application and function configuration, and the variables Fn sets.
fn config_env(f: &Value, app: Option<&Value>) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    for cfg in [app.map(|a| &a["config"]), Some(&f["config"])]
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
    {
        for (k, v) in cfg {
            if let Some(s) = v.as_str() {
                env.insert(k.clone(), s.to_string());
            }
        }
    }
    if let Some(name) = app.and_then(|a| a["displayName"].as_str()) {
        env.insert("FN_APP_NAME".into(), name.into());
    }
    if let Some(name) = f["displayName"].as_str() {
        env.insert("FN_FN_NAME".into(), name.into());
    }
    env.insert(
        "FN_MEMORY".into(),
        f["memoryInMBs"].as_u64().unwrap_or(128).to_string(),
    );
    env.insert("FN_TYPE".into(), "sync".into());
    env
}

fn inline_source(f: &Value) -> Option<Vec<u8>> {
    if let Some(img) = f["image"].as_str().and_then(data_url) {
        return Some(img);
    }
    let code = f["config"]["MCLE_CODE"].as_str()?;
    if let Some(d) = data_url(code) {
        return Some(d);
    }
    Some(code.as_bytes().to_vec())
}

impl Functions {
    fn invoke_detached(self: Arc<Self>, ctx: &RequestContext, message: &Value) {
        let text = |key: &str| message[key].as_str().unwrap_or_default().to_string();
        let input = OpInput {
            method: "POST".into(),
            path: String::new(),
            query: Vec::new(),
            path_params: vec![("functionId".into(), text("functionId"))],
            headers: vec![("fn-invoke-type".into(), "detached".into())],
            body: Value::Null,
            raw: Bytes::from(text("body")),
        };
        let ctx = ctx.clone();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        // A deleted or broken function loses the message, as a failed delivery does.
        runtime.spawn(async move {
            let _ = self.invoke(&ctx, &input).await;
        });
    }

    async fn invoke(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let fid = input.param("functionId").unwrap_or_default();
        let f = self.ocids.get(ctx, &KINDS[FUNCTION], fid)?;
        if f["lifecycleState"] != "ACTIVE" {
            return Err(CloudError::new(
                ErrorKind::Conflict,
                "The function is not in the ACTIVE state".to_string(),
            )
            .with_code("IncorrectState"));
        }
        let call = self.ocids.new_ocid(ctx, "fncall");
        let detached = input
            .header("fn-invoke-type")
            .is_some_and(|t| t.eq_ignore_ascii_case("detached"));

        if let Some(source) = inline_source(&f) {
            let app = f["applicationId"]
                .as_str()
                .and_then(|aid| self.ocids.get(ctx, &KINDS[APP], aid).ok());
            let mut env = config_env(&f, app.as_ref());
            let timeout_secs = f["timeoutInSeconds"].as_u64().unwrap_or(30);
            env.insert("FN_TIMEOUT".into(), timeout_secs.to_string());

            let runtime = env
                .get("MCLE_RUNTIME")
                .cloned()
                .unwrap_or_else(|| "python3.11".into());
            let handler = env
                .get("MCLE_HANDLER")
                .cloned()
                .unwrap_or_else(|| "func.handler".into());

            // No unpacked limit is documented; Lambda's is used.
            if mcle_runtime::zip::too_large(&source, mcle_runtime::zip::MAX_UNPACKED) {
                return Err(CloudError::invalid(
                    "The function code is too large when uncompressed".to_string(),
                )
                .with_code("InvalidParameter"));
            }
            let (code, files) = if mcle_runtime::zip::is_zip(&source) {
                (Bytes::from(source), Vec::new())
            } else {
                let module = handler.split('.').next().unwrap_or("func");
                let ext = if runtime.starts_with("node") {
                    "js"
                } else {
                    "py"
                };
                (
                    Bytes::new(),
                    vec![(format!("{module}.{ext}"), Bytes::from(source))],
                )
            };

            let inv = Invocation {
                function: pool_key(ctx, fid),
                arn: fid.to_string(),
                request_id: call.clone(),
                runtime,
                handler,
                flavor: Flavor::Lambda,
                code,
                files,
                env,
                timeout: Duration::from_secs(timeout_secs),
                payload: input.raw.clone(),
                client_context: None,
                memory_mb: 0,
                image: None,
            };

            if detached {
                let origin = self.origin(&ctx.sandbox);
                let functions = RuntimeFunctions::of(&self.host);
                tokio::spawn(async move {
                    let _ = functions.invoke_in(origin, &inv).await;
                });
                return Ok(OpOutput::empty(202).with_header("fn-call-id", call));
            }

            let out = RuntimeFunctions::of(&self.host)
                .invoke_in(self.origin(&ctx.sandbox), &inv)
                .await;
            if let Some(err) = out.error {
                return Err(CloudError::new(
                    ErrorKind::Internal,
                    format!("Function invoke failed: {err}"),
                )
                .with_code("FunctionInvokeFailed")
                .with_status(502));
            }
            return Ok(OpOutput {
                status: 200,
                headers: vec![("fn-call-id".into(), call)],
                body: Body::Bytes {
                    content_type: "application/json".into(),
                    data: out.payload,
                },
            });
        }

        if let Some(image) = f["image"].as_str().filter(|i| !i.is_empty()) {
            if let Some(out) = self.invoke_image(ctx, input, &f, image, &call).await? {
                return Ok(out);
            }
        }

        if detached {
            return Ok(OpOutput::empty(202).with_header("fn-call-id", call));
        }
        let content_type = input
            .header("content-type")
            .unwrap_or("application/octet-stream")
            .to_string();
        Ok(OpOutput {
            status: 200,
            headers: vec![("fn-call-id".into(), call)],
            body: Body::Bytes {
                content_type,
                data: input.raw.clone(),
            },
        })
    }

    /// Runs the function's image. `None` keeps the reply of an instance that runs no
    /// containers, for a reference that was never pushed here.
    async fn invoke_image(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        f: &Value,
        image: &str,
        call: &str,
    ) -> Result<Option<OpOutput>, CloudError> {
        let functions = RuntimeFunctions::of(&self.host);
        let app = f["applicationId"]
            .as_str()
            .and_then(|aid| self.ocids.get(ctx, &KINDS[APP], aid).ok());
        let mut env = config_env(f, app.as_ref());
        let timeout = f["timeoutInSeconds"].as_u64().unwrap_or(30);
        env.insert("FN_TIMEOUT".into(), timeout.to_string());

        // OCIR names, and this emulator's own, are repositories of MCLE's registry.
        let path = image.split_once('/').and_then(|(host, path)| {
            (host.ends_with(".ocir.io")
                || (host.starts_with("ocir.") && host.ends_with(".oci.oraclecloud.com"))
                || mcle_engine_registry::is_endpoint(host))
            .then_some(path)
        });
        let local = path.and_then(|p| mcle_engine_registry::local_pull(&ctx.sandbox, p));
        let reference = match &local {
            Some((reference, token)) => ImageRef {
                reference: reference.clone(),
                auth: Some(RegistryAuth {
                    username: token.clone(),
                    password: token.clone(),
                }),
            },
            None => ImageRef {
                reference: image.to_string(),
                auth: None,
            },
        };
        let fid = f["id"].as_str().unwrap_or_default();
        let inv = Invocation {
            function: pool_key(ctx, fid),
            arn: fid.to_string(),
            request_id: call.to_string(),
            runtime: "image".into(),
            handler: String::new(),
            flavor: Flavor::Lambda,
            code: Bytes::new(),
            files: Vec::new(),
            env,
            timeout: Duration::from_secs(timeout),
            payload: input.raw.clone(),
            client_context: None,
            memory_mb: u32::try_from(f["memoryInMBs"].as_u64().unwrap_or(128)).unwrap_or(u32::MAX),
            image: Some(FunctionImage {
                image: reference,
                protocol: ImageProtocol::Fn {
                    content_type: input
                        .header("content-type")
                        .unwrap_or("application/json")
                        .to_string(),
                },
                ..Default::default()
            }),
        };
        if let Some(why) = functions.image_unavailable(&inv) {
            let pushed = path.is_some_and(|p| {
                let (repo, tag) = p
                    .split_once('@')
                    .or_else(|| p.rsplit_once(':'))
                    .unwrap_or((p, "latest"));
                RegistryEngine::new(&self.host)
                    .manifest(&ctx.sandbox, repo, tag)
                    .is_ok()
            });
            if functions.containers().is_some() || pushed {
                return Err(CloudError::new(ErrorKind::NotImplemented, why));
            }
            return Ok(None);
        }
        if functions.containers().is_none() || functions.mode == FunctionsMode::Mock {
            return Ok(None);
        }
        let origin = self.origin(&ctx.sandbox);
        if input
            .header("fn-invoke-type")
            .is_some_and(|t| t.eq_ignore_ascii_case("detached"))
        {
            tokio::spawn(async move {
                let _ = functions.invoke_in(origin, &inv).await;
            });
            return Ok(Some(
                OpOutput::empty(202).with_header("fn-call-id", call.to_string()),
            ));
        }
        let out = functions.invoke_in(origin, &inv).await;
        if let Some(err) = out.error {
            let message = String::from_utf8_lossy(&out.payload);
            return Err(CloudError::new(
                ErrorKind::Internal,
                format!("Function invoke failed: {err}: {message}"),
            )
            .with_code("FunctionInvokeFailed")
            .with_status(502));
        }
        Ok(Some(OpOutput {
            status: 200,
            headers: vec![("fn-call-id".into(), call.to_string())],
            body: Body::Bytes {
                content_type: "application/octet-stream".into(),
                data: out.payload,
            },
        }))
    }

    async fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if op == "ListWorkRequests" {
            let compartment = input
                .query("compartmentId")
                .ok_or_else(|| mcle_cloud_oci::ocid::invalid("compartmentId is required"))?;
            let items = self.ocids.work_requests(ctx, Some(compartment));
            return Ok(OpOutput::json(json!({"items": items})));
        }
        if let Some(out) = self.ocids.serve_work_requests(ctx, op, input) {
            // The Functions API wraps errors and logs in a collection.
            return match op {
                "GetWorkRequest" => out,
                _ => out.map(|_| OpOutput::json(json!({"items": []}))),
            };
        }
        if op == "InvokeFunction" {
            return self.invoke(ctx, input).await;
        }
        let mut input = input.clone();
        match op {
            "CreateApplication" => {
                for subnet in input.body["subnetIds"].as_array().into_iter().flatten() {
                    self.ocids
                        .get(ctx, &SUBNET, subnet.as_str().unwrap_or_default())?;
                }
                self.ocids.refuse_duplicate(
                    ctx,
                    &KINDS[APP],
                    &input.body,
                    "displayName",
                    "compartmentId",
                )?;
            }
            "CreateFunction" => {
                self.ocids.inherit(
                    ctx,
                    &KINDS[APP],
                    &mut input.body,
                    "applicationId",
                    &["compartmentId"],
                )?;
                self.ocids.refuse_duplicate(
                    ctx,
                    &KINDS[FUNCTION],
                    &input.body,
                    "displayName",
                    "applicationId",
                )?;
                let id = self.ocids.new_ocid(ctx, KINDS[FUNCTION].ocid);
                let slug = &id[id.len() - 12..];
                let region = Ocids::region(ctx);
                input.body["id"] = json!(id);
                input.body["invokeEndpoint"] = json!(format!(
                    "https://{slug}.{region}.functions.oci.oraclecloud.com"
                ));
                let mut source = input.body["sourceDetails"].clone();
                if source.is_null() {
                    source = json!({"sourceType": "CONTAINER_IMAGE", "image": input.body["image"]});
                }
                if source["imageDigest"].is_null() {
                    source["imageDigest"] = input.body["imageDigest"].clone();
                }
                if source["imageDigest"].is_null() {
                    source["imageDigest"] = json!(format!("sha256:{}", &id[id.len() - 60..]));
                }
                input.body["image"] = source["image"].clone();
                input.body["imageDigest"] = source["imageDigest"].clone();
                input.body["sourceDetails"] = source;
            }
            "UpdateFunction" | "DeleteFunction" => {
                if let Some(fid) = input.param("functionId") {
                    RuntimeFunctions::of(&self.host).evict(&pool_key(ctx, fid));
                }
            }
            "DeleteApplication" => {
                let id = input.param("applicationId").unwrap_or_default();
                self.ocids
                    .refuse_children(ctx, &KINDS[FUNCTION], "applicationId", id)?;
            }
            _ => {}
        }
        self.ocids
            .serve(ctx, &KINDS, op, &input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("functions", op)))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Functions {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }
    fn inspector(&self) -> Option<&dyn Inspector> {
        Some(self)
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        self.handle(ctx, meta.name, &input).await
    }
}

impl Functions {
    fn origin(&self, sb: &SandboxId) -> mcle_runtime::Origin {
        mcle_runtime::Origin {
            sandbox: sb.clone(),
            cloud: CloudId::OCI,
            service: "functions",
            time: self.host.clock.now(),
        }
    }
}

impl Inspector for Functions {
    fn invocations(&self, sb: &SandboxId) -> Vec<(String, InspectedInvocation)> {
        mcle_runtime::Functions::of(&self.host)
            .history(&CloudId::OCI, "functions", sb)
            .into_iter()
            .map(|i| (i.function.clone(), i))
            .collect()
    }

    fn forget(&self, sb: Option<&SandboxId>) {
        mcle_runtime::Functions::of(&self.host).forget_history(&CloudId::OCI, "functions", sb);
    }
}
