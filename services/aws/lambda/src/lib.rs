#![forbid(unsafe_code)]

mod extras;
#[path = "../gen/mod.rs"]
pub mod gen;
mod layers;
mod triggers;
mod urls;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use bytes::Bytes;
use mcle_cloud_aws::sessions::{self, Session};
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_engine_object::ObjectEngine;
use mcle_runtime::{Flavor, FunctionImage, Functions, ImageProtocol, Invocation, Outcome};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::inspect::InspectedInvocation;
use mcle_sdk::io::Body;
use mcle_sdk::traits::{ImageRef, RegistryAuth};
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use mcle_sdk::{CloudId, Inspector, SandboxId};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use time::format_description::well_known::Rfc3339;

const CODE_NS: &str = "lambda-code";
/// The access key of the session each function last used for its execution role.
const SESSION_NS: &str = "lambda-role-sessions";
const SESSION_SECS: i64 = 43_200;
const MAX_PAYLOAD: usize = 6 * 1024 * 1024;

/// Function records hold `$LATEST`; published versions, aliases, the resource policy and the
/// code digest live beside it in the record. Code bytes are kept once per digest.
pub struct Lambda {
    generic: GenericCrudFacade,
    host: Host,
    queues: mcle_engine_queue::QueueEngine,
    pollers: triggers::Pollers,
    /// Held while a function record is read, changed and written back.
    records: std::sync::Mutex<()>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    let lam = Arc::new(Lambda {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
        queues: mcle_engine_queue::QueueEngine::new(host),
        records: Default::default(),
        pollers: triggers::Pollers::default(),
    });
    triggers::register(&lam);
    urls::register(&lam);
    Arc::new(Facade(lam))
}

/// The registered facade; the relay handler and pollers hold weak references to the inner state.
struct Facade(Arc<Lambda>);

pub(crate) fn not_found(msg: String) -> CloudError {
    CloudError::not_found(msg).with_code("ResourceNotFoundException")
}

pub(crate) fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg.into()).with_code("InvalidParameterValueException")
}

fn conflict(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, msg.into()).with_code("ResourceConflictException")
}

pub(crate) fn public(body: &Value) -> Value {
    let mut v = body.clone();
    if let Some(o) = v.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    v
}

pub(crate) fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

/// Splits a name, partial ARN or ARN into the function name and an optional qualifier.
pub(crate) fn parse_name(s: &str) -> (String, Option<String>) {
    let rest = s.split(":function:").nth(1).unwrap_or(s);
    match rest.split_once(':') {
        Some((n, q)) => (n.to_string(), Some(q.to_string())),
        None => (rest.to_string(), None),
    }
}

pub(crate) fn now_iso(host: &Host) -> String {
    let t = host.clock.now();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000+0000",
        t.year(),
        t.month() as u8,
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// The image a function runs from. An ECR name, or this emulator's own registry, stands for
/// MCLE's registry, so nothing is asked of the real ECR.
fn function_image(ctx: &RequestContext, cfg: &Value) -> FunctionImage {
    let uri = cfg["_ImageUri"].as_str().unwrap_or_default();
    let local = uri.split_once('/').and_then(|(host, path)| {
        let labels: Vec<&str> = host.split('.').collect();
        let ecr = matches!(labels[..], [_, "dkr", "ecr", _, "amazonaws", "com", ..]);
        (ecr || mcle_engine_registry::is_endpoint(host))
            .then(|| mcle_engine_registry::local_pull(&ctx.sandbox, path))
            .flatten()
    });
    let image = match local {
        Some((reference, token)) => ImageRef {
            reference,
            auth: Some(RegistryAuth {
                username: token.clone(),
                password: token,
            }),
        },
        None => ImageRef {
            reference: uri.to_string(),
            auth: None,
        },
    };
    let config = &cfg["ImageConfig"];
    let strings = |k: &str| -> Vec<String> {
        config[k]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    };
    FunctionImage {
        image,
        entrypoint: strings("EntryPoint"),
        command: strings("Command"),
        working_dir: config["WorkingDirectory"].as_str().map(str::to_string),
        protocol: ImageProtocol::RuntimeApi,
    }
}

impl Lambda {
    pub(crate) fn record(
        &self,
        ctx: &RequestContext,
        name: &str,
    ) -> Result<CrudRecord, CloudError> {
        let (account, region) = scope(ctx);
        self.generic
            .engine()
            .get(
                &ctx.sandbox,
                "function",
                &format!("{account}/{region}/{name}"),
            )
            .ok_or_else(|| {
                not_found(format!(
                    "Function not found: arn:aws:lambda:{region}:{account}:function:{name}"
                ))
            })
    }

    /// The function and qualifier named by the `FunctionName` path parameter and `Qualifier`.
    fn target(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(CrudRecord, Option<String>), CloudError> {
        let (name, q) = parse_name(
            input
                .param("FunctionName")
                .or(input.param("Resource"))
                .unwrap_or_default(),
        );
        let q = input.query("Qualifier").map(str::to_string).or(q);
        Ok((self.record(ctx, &name)?, q))
    }

    fn save(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        body: Value,
    ) -> Result<CrudRecord, CloudError> {
        self.generic.engine().replace(&ctx.sandbox, rec, body)
    }

    fn store_code(&self, ctx: &RequestContext, zip: &[u8]) -> (String, String) {
        let digest = Sha256::digest(zip);
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        self.host
            .state
            .put(CODE_NS, &ctx.sandbox, &hex, Value::String(B64.encode(zip)));
        (hex, B64.encode(digest))
    }

    fn load_code(&self, ctx: &RequestContext, key: &str) -> Bytes {
        self.host
            .state
            .get(CODE_NS, &ctx.sandbox, key)
            .and_then(|v| v.as_str().and_then(|s| B64.decode(s).ok()))
            .map(Bytes::from)
            .unwrap_or_default()
    }

    /// Reads `Code` (`ZipFile`, `S3Bucket`/`S3Key`, or `ImageUri`) into configuration fields.
    fn apply_code(
        &self,
        ctx: &RequestContext,
        code: &Value,
        body: &mut Map<String, Value>,
    ) -> Result<(), CloudError> {
        if let Some(uri) = code["ImageUri"].as_str() {
            body.insert("PackageType".into(), json!("Image"));
            body.insert("CodeSize".into(), json!(0));
            body.insert("_ImageUri".into(), json!(uri));
            body.insert(
                "CodeSha256".into(),
                json!(B64.encode(Sha256::digest(uri.as_bytes()))),
            );
            return Ok(());
        }
        let zip = if let Some(z) = code["ZipFile"].as_str() {
            B64.decode(z)
                .map_err(|_| invalid("Could not unzip uploaded file. Please check your file, then try to upload again."))?
        } else if let (Some(bucket), Some(key)) =
            (code["S3Bucket"].as_str(), code["S3Key"].as_str())
        {
            let (account, _) = scope(ctx);
            ObjectEngine::new(&self.host)
                .get(&ctx.sandbox, &format!("{account}/{bucket}"), key, code["S3ObjectVersion"].as_str())
                .map_err(|_| {
                    invalid(format!("Error occurred while GetObject. S3 Error Code: NoSuchKey. S3 Error Message: The specified key does not exist. (bucket {bucket}, key {key})"))
                })?
                .data
        } else {
            return Ok(());
        };
        let limit = mcle_runtime::zip::MAX_UNPACKED;
        let unzipped = if mcle_runtime::zip::is_zip(&zip) {
            mcle_runtime::zip::check(&zip, limit)
        } else {
            Err("not a zip".into())
        };
        if let Err(e) = unzipped {
            return Err(invalid(if e.starts_with(mcle_runtime::zip::TOO_LARGE) {
                format!("Unzipped size must be smaller than {limit} bytes")
            } else {
                "Could not unzip uploaded file. Please check your file, then try to upload again."
                    .into()
            }));
        }
        let (key, sha) = self.store_code(ctx, &zip);
        body.insert("_code".into(), json!(key));
        body.insert("CodeSha256".into(), json!(sha));
        body.insert("CodeSize".into(), json!(zip.len()));
        Ok(())
    }

    fn versions(rec: &CrudRecord) -> Vec<Value> {
        rec.body["_versions"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// The configuration a qualifier selects and the version it resolves to.
    pub(crate) fn resolve(
        &self,
        rec: &CrudRecord,
        q: Option<&str>,
    ) -> Result<(Value, String), CloudError> {
        let arn = rec.body["FunctionArn"].as_str().unwrap_or_default();
        let missing = |q: &str| not_found(format!("Function not found: {arn}:{q}"));
        match q {
            None | Some("$LATEST") => Ok((rec.body.clone(), "$LATEST".into())),
            Some(v) if v.chars().all(|c| c.is_ascii_digit()) => Self::versions(rec)
                .into_iter()
                .find(|x| x["Version"] == v)
                .map(|x| (x, v.to_string()))
                .ok_or_else(|| missing(v)),
            Some(alias) => {
                let a = rec.body["_aliases"]
                    .get(alias)
                    .ok_or_else(|| missing(alias))?;
                let mut version = a["FunctionVersion"]
                    .as_str()
                    .unwrap_or("$LATEST")
                    .to_string();
                if let Some(weights) = a["RoutingConfig"]["AdditionalVersionWeights"].as_object() {
                    let roll = (self.host.ids.next_u64() % 10_000) as f64 / 10_000.0;
                    let mut acc = 0.0;
                    for (v, w) in weights {
                        acc += w.as_f64().unwrap_or(0.0);
                        if roll < acc {
                            version = v.clone();
                            break;
                        }
                    }
                }
                self.resolve(rec, Some(&version))
            }
        }
    }

    fn version_view(rec: &CrudRecord, cfg: &Value, version: &str) -> Value {
        let mut v = public(cfg);
        if version != "$LATEST" {
            v["FunctionArn"] = json!(format!(
                "{}:{version}",
                rec.body["FunctionArn"].as_str().unwrap_or_default()
            ));
        }
        v
    }

    fn publish(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        expect_sha: Option<&str>,
        desc: Option<&str>,
    ) -> Result<Value, CloudError> {
        if let Some(sha) = expect_sha {
            if rec.body["CodeSha256"] != sha {
                return Err(CloudError::new(ErrorKind::InvalidArgument, format!("CodeSHA256 ({sha}) is different from current CodeSHA256 in $LATEST ({}). Please try again with the CodeSHA256 in $LATEST.", rec.body["CodeSha256"].as_str().unwrap_or_default()))
                    .with_code("InvalidParameterValueException"));
            }
        }
        let mut versions = Self::versions(&rec);
        let same = |v: &Value| {
            v["CodeSha256"] == rec.body["CodeSha256"] && v["_config_rev"] == rec.body["RevisionId"]
        };
        if let Some(v) = versions.last().filter(|v| same(v)) {
            let n = v["Version"].as_str().unwrap_or("1").to_string();
            return Ok(Self::version_view(&rec, v, &n));
        }
        let n = rec.body["_next_version"].as_u64().unwrap_or(1);
        let mut snap = rec.body.clone();
        if let Some(o) = snap.as_object_mut() {
            o.retain(|k, _| {
                !matches!(
                    k.as_str(),
                    "_versions" | "_aliases" | "_policy" | "_next_version" | "_Provisioned"
                )
            });
        }
        snap["Version"] = json!(n.to_string());
        snap["_config_rev"] = rec.body["RevisionId"].clone();
        snap["RevisionId"] = json!(self.host.ids.uuid().to_string());
        snap["LastModified"] = json!(now_iso(&self.host));
        if let Some(d) = desc {
            snap["Description"] = json!(d);
        }
        versions.push(snap.clone());
        let mut body = rec.body.clone();
        body["_versions"] = json!(versions);
        body["_next_version"] = json!(n + 1);
        let rec = self.save(ctx, rec, body)?;
        Ok(Self::version_view(&rec, &snap, &n.to_string()))
    }

    fn alias_view(rec: &CrudRecord, name: &str, a: &Value) -> Value {
        let mut v = json!({
            "AliasArn": format!("{}:{name}", rec.body["FunctionArn"].as_str().unwrap_or_default()),
            "Name": name,
            "FunctionVersion": a["FunctionVersion"],
            "Description": a["Description"].as_str().unwrap_or(""),
            "RevisionId": a["RevisionId"],
        });
        if a["RoutingConfig"].is_object() {
            v["RoutingConfig"] = a["RoutingConfig"].clone();
        }
        v
    }

    async fn invoke(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let (rec, q) = self.target(ctx, input)?;
        let (cfg, version) = self.resolve(&rec, q.as_deref())?;
        if input.raw.len() > MAX_PAYLOAD {
            return Err(CloudError::new(ErrorKind::InvalidArgument, format!("Request must be smaller than {MAX_PAYLOAD} bytes for the InvokeFunction operation"))
                .with_code("RequestTooLargeException")
                .with_status(413));
        }
        if !input.raw.is_empty() && serde_json::from_slice::<Value>(&input.raw).is_err() {
            return Err(CloudError::invalid(
                "Could not parse request body into json: Could not parse payload into json"
                    .to_string(),
            )
            .with_code("InvalidRequestContentException"));
        }
        if rec.body["_Concurrency"]["ReservedConcurrentExecutions"] == 0 {
            return Err(
                CloudError::new(ErrorKind::Throttled, "Rate Exceeded.".to_string())
                    .with_code("TooManyRequestsException")
                    .with_status(429),
            );
        }
        let kind = input
            .header("x-amz-invocation-type")
            .unwrap_or("RequestResponse");
        if kind == "DryRun" {
            return Ok(OpOutput::empty(204));
        }
        let inv = self.invocation(ctx, &rec, &cfg, &version, input);
        if let Some(why) = Functions::of(&self.host).image_unavailable(&inv) {
            return Err(CloudError::new(ErrorKind::NotImplemented, why));
        }
        if kind == "Event" {
            let origin = self.origin(&ctx.sandbox);
            let functions = Functions::of(&self.host);
            tokio::spawn(async move {
                functions.invoke_in(origin, &inv).await;
            });
            return Ok(OpOutput::empty(202).with_header("X-Amz-Executed-Version", version));
        }
        let origin = self.origin(&ctx.sandbox);
        let out = Functions::of(&self.host).invoke_in(origin, &inv).await;
        let mut resp = OpOutput {
            status: 200,
            headers: vec![("X-Amz-Executed-Version".into(), version)],
            body: Body::Bytes {
                content_type: "application/json".into(),
                data: timed_out_payload(&out, &self.host),
            },
        };
        if out.error.is_some() {
            resp.headers
                .push(("X-Amz-Function-Error".into(), "Unhandled".into()));
        }
        if input.header("x-amz-log-type") == Some("Tail") {
            resp.headers
                .push(("X-Amz-Log-Result".into(), tail(&out, &cfg, &inv)));
        }
        Ok(resp)
    }

    pub(crate) fn invocation(
        &self,
        ctx: &RequestContext,
        rec: &CrudRecord,
        cfg: &Value,
        version: &str,
        input: &OpInput,
    ) -> Invocation {
        let (account, region) = scope(ctx);
        let name = rec.body["FunctionName"].as_str().unwrap_or_default();
        let runtime = cfg["Runtime"].as_str().unwrap_or_default();
        let mut env: std::collections::BTreeMap<String, String> = [
            ("AWS_LAMBDA_FUNCTION_NAME", name.to_string()),
            ("AWS_LAMBDA_FUNCTION_VERSION", version.to_string()),
            (
                "AWS_LAMBDA_FUNCTION_MEMORY_SIZE",
                cfg["MemorySize"].as_u64().unwrap_or(128).to_string(),
            ),
            ("AWS_LAMBDA_LOG_GROUP_NAME", format!("/aws/lambda/{name}")),
            (
                "AWS_LAMBDA_LOG_STREAM_NAME",
                format!(
                    "{}/[{version}]{}",
                    now_iso(&self.host)
                        .get(..10)
                        .unwrap_or_default()
                        .replace('-', "/"),
                    // Stable, as a changing variable would replace the warm worker on each call.
                    mcle_cloud_aws::md5::hex(
                        format!(
                            "{account}/{name}:{version}:{}",
                            cfg["RevisionId"].as_str().unwrap_or_default()
                        )
                        .as_bytes()
                    )
                ),
            ),
            ("AWS_REGION", region.clone()),
            ("AWS_DEFAULT_REGION", region),
            ("AWS_EXECUTION_ENV", format!("AWS_Lambda_{runtime}")),
            ("AWS_ACCESS_KEY_ID", sandbox_key(ctx, input)),
            ("AWS_SECRET_ACCESS_KEY", "test".into()),
            ("AWS_ENDPOINT_URL", ctx.public_base_url.clone()),
            ("TZ", ":UTC".into()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        if let Some(s) = self.role_session(ctx, cfg["Role"].as_str().unwrap_or_default(), name) {
            env.insert("AWS_ACCESS_KEY_ID".into(), s.access_key_id);
            env.insert("AWS_SECRET_ACCESS_KEY".into(), s.secret_access_key);
            env.insert("AWS_SESSION_TOKEN".into(), s.session_token);
        }
        if let Some(vars) = cfg["Environment"]["Variables"].as_object() {
            for (k, v) in vars {
                env.insert(
                    k.clone(),
                    v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string()),
                );
            }
        }
        let image = (cfg["PackageType"] == "Image").then(|| function_image(ctx, cfg));
        let files = self.layer_files(ctx, cfg, &mut env);
        Invocation {
            function: format!("{}|{account}/{name}:{version}", ctx.sandbox.0),
            arn: rec.body["FunctionArn"]
                .as_str()
                .map(|a| {
                    if version == "$LATEST" {
                        a.to_string()
                    } else {
                        format!("{a}:{version}")
                    }
                })
                .unwrap_or_default(),
            request_id: self.host.ids.uuid().to_string(),
            runtime: if image.is_some() {
                "image".into()
            } else {
                runtime.to_string()
            },
            handler: cfg["Handler"].as_str().unwrap_or_default().to_string(),
            flavor: Flavor::Lambda,
            code: cfg["_code"]
                .as_str()
                .map(|k| self.load_code(ctx, k))
                .unwrap_or_default(),
            files,
            env,
            timeout: Duration::from_secs(cfg["Timeout"].as_u64().unwrap_or(3)),
            payload: if input.raw.is_empty() {
                Bytes::from_static(b"{}")
            } else {
                input.raw.clone()
            },
            client_context: input.header("x-amz-client-context").map(str::to_string),
            memory_mb: u32::try_from(cfg["MemorySize"].as_u64().unwrap_or(128)).unwrap_or(u32::MAX),
            image,
        }
    }

    /// Credentials of the execution role, so that the function's own calls are judged by its
    /// policies. `None` when no such role exists here: the function then keeps the caller's key.
    fn role_session(&self, ctx: &RequestContext, role: &str, function: &str) -> Option<Session> {
        let account = role.split(':').nth(4).filter(|a| !a.is_empty())?;
        let name = role.rsplit('/').next()?;
        let sb = &ctx.sandbox;
        CrudEngine::new(&self.host).get(sb, "role", &format!("{account}/{name}"))?;
        let arn = format!("arn:aws:sts::{account}:assumed-role/{name}/{function}");
        let key = format!("{role}|{function}");
        // Kept until shortly before it expires: new credentials would replace warm workers.
        let still_good = (self.host.clock.now() + Duration::from_secs(900))
            .format(&Rfc3339)
            .ok()?;
        if let Some(s) = self
            .host
            .state
            .get(SESSION_NS, sb, &key)
            .and_then(|v| sessions::lookup(&self.host, v.as_str()?))
            .filter(|s| s.expiration > still_good)
        {
            return Some(s);
        }
        let mut s = sessions::mint(
            &self.host,
            account,
            &arn,
            &format!("AROA{}:{function}", name.to_ascii_uppercase()),
            SESSION_SECS,
        );
        s.sandbox = Some(sb.0.clone());
        s.role_arn = Some(role.to_string());
        sessions::save(&self.host, &s);
        self.host
            .state
            .put(SESSION_NS, sb, &key, json!(s.access_key_id));
        Some(s)
    }

    /// Async invocation settings per qualifier, kept on the function as `_EventInvokeConfig`.
    fn event_invoke_config(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        rec: CrudRecord,
        q: Option<&str>,
    ) -> Result<OpOutput, CloudError> {
        let arn = rec.body["FunctionArn"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let qualifier = q.unwrap_or("$LATEST").to_string();
        let mut configs = rec.body["_EventInvokeConfig"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let missing = || {
            not_found(format!(
                "The function {arn} doesn't have an EventInvokeConfig"
            ))
        };
        let view = |qualifier: &str, c: &Value| {
            let mut v = c.clone();
            v["FunctionArn"] = json!(if qualifier == "$LATEST" {
                format!("{arn}:$LATEST")
            } else {
                format!("{arn}:{qualifier}")
            });
            v
        };
        let b = &input.body;
        Ok(match op {
            "PutFunctionEventInvokeConfig" | "UpdateFunctionEventInvokeConfig" => {
                let mut c = match (op, configs.get(&qualifier)) {
                    ("UpdateFunctionEventInvokeConfig", Some(c)) => c.clone(),
                    ("UpdateFunctionEventInvokeConfig", None) => return Err(missing()),
                    _ => json!({}),
                };
                for k in [
                    "MaximumRetryAttempts",
                    "MaximumEventAgeInSeconds",
                    "DestinationConfig",
                ] {
                    let Some(v) = b.get(k).filter(|v| !v.is_null()) else {
                        continue;
                    };
                    match (k, v.as_object(), c[k].as_object_mut()) {
                        ("DestinationConfig", Some(given), Some(stored)) => {
                            for (dk, dv) in given {
                                stored.insert(dk.clone(), dv.clone());
                            }
                        }
                        _ => c[k] = v.clone(),
                    }
                }
                if c.get("DestinationConfig").is_none() {
                    c["DestinationConfig"] = json!({"OnSuccess": {}, "OnFailure": {}});
                }
                c["LastModified"] = json!(self.host.clock.now().unix_timestamp() as f64);
                configs.insert(qualifier.clone(), c.clone());
                let mut body = rec.body.clone();
                body["_EventInvokeConfig"] = Value::Object(configs);
                self.save(ctx, rec, body)?;
                OpOutput::json(view(&qualifier, &c))
            }
            "GetFunctionEventInvokeConfig" => OpOutput::json(view(
                &qualifier,
                configs.get(&qualifier).ok_or_else(missing)?,
            )),
            "DeleteFunctionEventInvokeConfig" => {
                configs.remove(&qualifier).ok_or_else(missing)?;
                let mut body = rec.body.clone();
                body["_EventInvokeConfig"] = Value::Object(configs);
                self.save(ctx, rec, body)?;
                OpOutput::empty(204)
            }
            _ => OpOutput::json(json!({
                "FunctionEventInvokeConfigs": configs.iter().map(|(k, c)| view(k, c)).collect::<Vec<_>>(),
            })),
        })
    }

    async fn custom(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if op == "GetAccountSettings" {
            // CloudFront keeps its functions under the same record type.
            let (account, region) = scope(ctx);
            let own = format!("{account}/{region}/");
            let fns: Vec<u64> = self
                .generic
                .engine()
                .list(&ctx.sandbox, "function", "")
                .iter()
                .filter(|r| r.id.starts_with(&own))
                .map(|r| r.body["CodeSize"].as_u64().unwrap_or(0))
                .collect();
            return Ok(OpOutput::json(json!({
                "AccountLimit": {"TotalCodeSize": 80530636800u64, "CodeSizeUnzipped": 262144000, "CodeSizeZipped": 52428800, "ConcurrentExecutions": 1000, "UnreservedConcurrentExecutions": 1000},
                "AccountUsage": {"TotalCodeSize": fns.iter().sum::<u64>(), "FunctionCount": fns.len()},
            })));
        }
        if op == "Invoke" {
            return self.invoke(ctx, input).await;
        }
        if op == "InvokeAsync" {
            let (rec, _) = self.target(ctx, input)?;
            let (cfg, version) = self.resolve(&rec, None)?;
            let inv = self.invocation(ctx, &rec, &cfg, &version, input);
            let origin = self.origin(&ctx.sandbox);
            let functions = Functions::of(&self.host);
            tokio::spawn(async move {
                functions.invoke_in(origin, &inv).await;
            });
            return Ok(OpOutput::json_status(202, json!({"Status": 202})));
        }
        if matches!(
            op,
            "CreateLayer" | "GetLayer" | "UpdateLayer" | "DeleteLayer"
        ) {
            return Err(CloudError::not_implemented(&ctx.service, &ctx.op));
        }
        // Nothing below awaits.
        let _records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        let (rec, q) = self.target(ctx, input)?;
        let resource = input.param("Resource").unwrap_or_default();
        if op == "UntagResource" && mcle_cloud_aws::foreign_arn(&ctx.scope, resource) {
            return Err(not_found(format!("Function not found: {resource}")));
        }
        if op.contains("FunctionUrlConfig") {
            return self.url_op(ctx, op, input, &rec, q.as_deref());
        }
        if op.contains("EventInvokeConfig") {
            return self.event_invoke_config(ctx, op, input, rec, q.as_deref());
        }
        let arn = rec.body["FunctionArn"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let b = &input.body;
        Ok(match op {
            "GetFunction" | "GetFunctionConfiguration" => {
                let (cfg, version) = self.resolve(&rec, q.as_deref())?;
                let conf = Self::version_view(&rec, &cfg, &version);
                if op == "GetFunctionConfiguration" {
                    return Ok(OpOutput::json(conf));
                }
                let mut out = json!({"Configuration": conf, "Tags": rec.body["_Tags"]});
                out["Code"] = match cfg["_ImageUri"].as_str() {
                    Some(uri) => {
                        json!({"RepositoryType": "ECR", "ImageUri": uri, "ResolvedImageUri": uri})
                    }
                    None => {
                        json!({"RepositoryType": "S3", "Location": format!("{}/lambda-code/{}", ctx.public_base_url, cfg["_code"].as_str().unwrap_or_default())})
                    }
                };
                if rec.body["_Concurrency"].is_object() {
                    out["Concurrency"] = rec.body["_Concurrency"].clone();
                }
                OpOutput::json(out)
            }
            "UpdateFunctionCode" => {
                if let Some(rid) = b["RevisionId"].as_str() {
                    if rec.body["RevisionId"] != rid {
                        return Err(CloudError::new(ErrorKind::Conflict, "The Revision Id provided does not match the latest Revision Id. Call the GetFunction/GetAlias API to retrieve the latest Revision Id".to_string()).with_code("PreconditionFailedException").with_status(412));
                    }
                }
                let config = rec.body["_CodeSigningConfig"]["CodeSigningConfigArn"]
                    .as_str()
                    .unwrap_or_default();
                self.check_signing(ctx, config, false)?;
                let mut fields = Map::new();
                self.apply_code(ctx, b, &mut fields)?;
                if fields.is_empty() {
                    return Err(invalid("Please provide a source for function code."));
                }
                if b["DryRun"] == true {
                    let mut v = public(&rec.body);
                    for (k, x) in fields.iter().filter(|(k, _)| !k.starts_with('_')) {
                        v[k] = x.clone();
                    }
                    return Ok(OpOutput::json(v));
                }
                let mut body = rec.body.clone();
                for (k, v) in fields {
                    body[k] = v;
                }
                body["LastModified"] = json!(now_iso(&self.host));
                body["RevisionId"] = json!(self.host.ids.uuid().to_string());
                body["LastUpdateStatus"] = json!("Successful");
                let rec = self.save(ctx, rec, body)?;
                Functions::of(&self.host).evict(&self.pool_prefix(ctx, &rec));
                if b["Publish"] == true {
                    return Ok(OpOutput::json(self.publish(ctx, rec, None, None)?));
                }
                OpOutput::json(public(&rec.body))
            }
            "PublishVersion" => {
                if let Some(rid) = b["RevisionId"].as_str() {
                    if rec.body["RevisionId"] != rid {
                        return Err(CloudError::new(
                            ErrorKind::Conflict,
                            "The Revision Id provided does not match the latest Revision Id."
                                .to_string(),
                        )
                        .with_code("PreconditionFailedException")
                        .with_status(412));
                    }
                }
                OpOutput::json_status(
                    201,
                    self.publish(
                        ctx,
                        rec,
                        b["CodeSha256"].as_str(),
                        b["Description"].as_str(),
                    )?,
                )
            }
            "ListVersionsByFunction" => {
                let mut all = vec![public(&rec.body)];
                for v in Self::versions(&rec) {
                    let n = v["Version"].as_str().unwrap_or_default().to_string();
                    all.push(Self::version_view(&rec, &v, &n));
                }
                OpOutput::json(json!({ "Versions": all }))
            }
            "DeleteFunction" => {
                match q.as_deref() {
                    None | Some("$LATEST") => {
                        self.generic
                            .engine()
                            .delete(&ctx.sandbox, "function", &rec.id);
                        Functions::of(&self.host).evict(&self.pool_prefix(ctx, &rec));
                    }
                    Some(v) => {
                        let aliased = rec.body["_aliases"]
                            .as_object()
                            .is_some_and(|a| a.values().any(|x| x["FunctionVersion"] == v));
                        if aliased {
                            return Err(conflict(format!("Unable to delete version because the following aliases reference it: {:?}", rec.body["_aliases"].as_object().map(|a| a.keys().cloned().collect::<Vec<_>>()).unwrap_or_default())));
                        }
                        let mut versions = Self::versions(&rec);
                        let before = versions.len();
                        versions.retain(|x| x["Version"] != v);
                        if versions.len() == before {
                            return Err(not_found(format!("Function not found: {arn}:{v}")));
                        }
                        let mut body = rec.body.clone();
                        body["_versions"] = json!(versions);
                        if let Some(o) = body["_Provisioned"].as_object_mut() {
                            o.remove(v);
                        }
                        self.save(ctx, rec, body)?;
                    }
                }
                OpOutput::empty(204)
            }
            "CreateAlias" | "UpdateAlias" => {
                let name = if op == "CreateAlias" {
                    b["Name"].as_str().unwrap_or_default().to_string()
                } else {
                    input.param("Name").unwrap_or_default().to_string()
                };
                let mut aliases = rec.body["_aliases"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                let existing = aliases.get(&name).cloned();
                match (&existing, op) {
                    (Some(_), "CreateAlias") => {
                        return Err(conflict(format!("Alias already exists: {arn}:{name}")))
                    }
                    (None, "UpdateAlias") => {
                        return Err(not_found(format!("Alias not found: {arn}:{name}")))
                    }
                    _ => {}
                }
                let mut a = existing.unwrap_or_else(|| json!({"Description": ""}));
                if let (Some(rid), "UpdateAlias") = (b["RevisionId"].as_str(), op) {
                    if a["RevisionId"] != rid {
                        return Err(CloudError::new(
                            ErrorKind::Conflict,
                            "The Revision Id provided does not match the latest Revision Id."
                                .to_string(),
                        )
                        .with_code("PreconditionFailedException")
                        .with_status(412));
                    }
                }
                for k in ["FunctionVersion", "Description", "RoutingConfig"] {
                    if !b[k].is_null() {
                        a[k] = b[k].clone();
                    }
                }
                let fv = a["FunctionVersion"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if fv != "$LATEST"
                    && !Self::versions(&rec)
                        .iter()
                        .any(|v| v["Version"] == fv.as_str())
                {
                    return Err(not_found(format!("Function not found: {arn}:{fv}")));
                }
                a["RevisionId"] = json!(self.host.ids.uuid().to_string());
                aliases.insert(name.clone(), a.clone());
                let mut body = rec.body.clone();
                body["_aliases"] = Value::Object(aliases);
                let rec = self.save(ctx, rec, body)?;
                OpOutput::json_status(
                    if op == "CreateAlias" { 201 } else { 200 },
                    Self::alias_view(&rec, &name, &a),
                )
            }
            "GetAlias" => {
                let name = input.param("Name").unwrap_or_default();
                let a = rec.body["_aliases"]
                    .get(name)
                    .ok_or_else(|| not_found(format!("Cannot find alias arn: {arn}:{name}")))?;
                OpOutput::json(Self::alias_view(&rec, name, a))
            }
            "DeleteAlias" => {
                let name = input.param("Name").unwrap_or_default();
                let mut body = rec.body.clone();
                if let Some(o) = body["_aliases"].as_object_mut() {
                    o.remove(name);
                }
                if let Some(o) = body["_Provisioned"].as_object_mut() {
                    o.remove(name);
                }
                self.save(ctx, rec, body)?;
                OpOutput::empty(204)
            }
            "ListAliases" => {
                let want = input.query("FunctionVersion");
                let aliases: Vec<Value> = rec.body["_aliases"]
                    .as_object()
                    .map(|m| {
                        m.iter()
                            .filter(|(_, a)| want.is_none_or(|w| a["FunctionVersion"] == w))
                            .map(|(n, a)| Self::alias_view(&rec, n, a))
                            .collect()
                    })
                    .unwrap_or_default();
                OpOutput::json(json!({ "Aliases": aliases }))
            }
            "PutFunctionConcurrency" => {
                let n = b["ReservedConcurrentExecutions"]
                    .as_u64()
                    .ok_or_else(|| invalid("ReservedConcurrentExecutions is required"))?;
                if n > 900 {
                    return Err(invalid("Specified ReservedConcurrentExecutions for function decreases account's UnreservedConcurrentExecution below its minimum value of [100]."));
                }
                if extras::provisioned_total(&rec.body, "") > n {
                    return Err(invalid(
                        "ReservedConcurrentExecutions is below the function's provisioned concurrency",
                    ));
                }
                let mut body = rec.body.clone();
                body["_Concurrency"] = json!({"ReservedConcurrentExecutions": n});
                self.save(ctx, rec, body)?;
                OpOutput::json(json!({"ReservedConcurrentExecutions": n}))
            }
            "GetFunctionConcurrency" => OpOutput::json(
                rec.body["_Concurrency"]
                    .as_object()
                    .map(|o| Value::Object(o.clone()))
                    .unwrap_or_else(|| json!({})),
            ),
            "DeleteFunctionConcurrency" => {
                let mut body = rec.body.clone();
                if let Some(o) = body.as_object_mut() {
                    o.remove("_Concurrency");
                }
                self.save(ctx, rec, body)?;
                OpOutput::empty(204)
            }
            "PutRuntimeManagementConfig" => {
                let mode = b["UpdateRuntimeOn"].as_str().unwrap_or("Auto");
                if !matches!(mode, "Auto" | "Manual" | "FunctionUpdate") {
                    return Err(invalid(format!("1 validation error detected: Value '{mode}' at 'updateRuntimeOn' failed to satisfy constraint: Member must satisfy enum value set: [Auto, FunctionUpdate, Manual]")));
                }
                let version_arn = b["RuntimeVersionArn"].as_str();
                if mode == "Manual" && version_arn.is_none() {
                    return Err(invalid(
                        "RuntimeVersionArn is required when UpdateRuntimeOn is Manual.",
                    ));
                }
                let mut cfg = json!({"UpdateRuntimeOn": mode});
                if let (Some(v), "Manual") = (version_arn, mode) {
                    cfg["RuntimeVersionArn"] = json!(v);
                }
                let mut body = rec.body.clone();
                body["_RuntimeManagement"] = cfg.clone();
                self.save(ctx, rec, body)?;
                cfg["FunctionArn"] = json!(arn);
                OpOutput::json(cfg)
            }
            "PutFunctionRecursionConfig" => {
                let mode = b["RecursiveLoop"].as_str().unwrap_or_default();
                if !matches!(mode, "Allow" | "Terminate") {
                    return Err(invalid(format!("1 validation error detected: Value '{mode}' at 'recursiveLoop' failed to satisfy constraint: Member must satisfy enum value set: [Allow, Terminate]")));
                }
                let mut body = rec.body.clone();
                body["_Recursion"] = json!({"RecursiveLoop": mode});
                self.save(ctx, rec, body)?;
                OpOutput::json(json!({"RecursiveLoop": mode}))
            }
            "UntagResource" => {
                let mut body = rec.body.clone();
                for (k, v) in &input.query {
                    if k == "tagKeys" {
                        if let Some(o) = body["_Tags"].as_object_mut() {
                            o.remove(v);
                        }
                    }
                }
                self.save(ctx, rec, body)?;
                OpOutput::empty(204)
            }
            "AddPermission" | "GetPolicy" | "RemovePermission" => {
                // A permission on a version or alias is that qualified function's own.
                let resource = match q.as_deref() {
                    Some(q) if q != "$LATEST" => format!("{arn}:{q}"),
                    _ => arn.clone(),
                };
                self.policy(ctx, op, rec, &resource, input)?
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }

    fn pool_prefix(&self, ctx: &RequestContext, rec: &CrudRecord) -> String {
        let (account, _) = scope(ctx);
        format!(
            "{}|{account}/{}:",
            ctx.sandbox.0,
            rec.body["FunctionName"].as_str().unwrap_or_default()
        )
    }

    fn policy(
        &self,
        ctx: &RequestContext,
        op: &str,
        rec: CrudRecord,
        arn: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        Ok(match op {
            "AddPermission" => {
                let b = &input.body;
                let sid = b["StatementId"].as_str().unwrap_or_default().to_string();
                let mut statements = rec.body["_policy"].as_array().cloned().unwrap_or_default();
                if statements
                    .iter()
                    .any(|s| s["Sid"] == sid.as_str() && s["Resource"] == arn)
                {
                    return Err(conflict(format!("The statement id ({sid}) provided already exists. Please provide a new statement id, or remove the existing statement.")));
                }
                let principal = b["Principal"].as_str().unwrap_or("*");
                let principal = if principal.ends_with(".amazonaws.com") {
                    json!({"Service": principal})
                } else if principal == "*" {
                    json!("*")
                } else {
                    json!({"AWS": principal})
                };
                let mut statement = json!({"Sid": sid, "Effect": "Allow", "Principal": principal, "Action": b["Action"], "Resource": arn});
                let mut cond = Map::new();
                if let Some(v) = b.get("SourceArn") {
                    cond.insert("ArnLike".into(), json!({"AWS:SourceArn": v}));
                }
                if let Some(v) = b.get("SourceAccount") {
                    cond.insert("StringEquals".into(), json!({"AWS:SourceAccount": v}));
                }
                if !cond.is_empty() {
                    statement["Condition"] = Value::Object(cond);
                }
                statements.push(statement.clone());
                let mut body = rec.body.clone();
                body["_policy"] = json!(statements);
                body["RevisionId"] = json!(self.host.ids.uuid().to_string());
                self.save(ctx, rec, body)?;
                OpOutput::json_status(201, json!({ "Statement": statement.to_string() }))
            }
            "GetPolicy" => {
                let statements = Some(
                    rec.body["_policy"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|s| s["Resource"] == arn)
                        .collect::<Vec<_>>(),
                )
                .filter(|a| !a.is_empty())
                .ok_or_else(|| not_found("The resource you requested does not exist.".into()))?;
                let doc =
                    json!({"Version": "2012-10-17", "Id": "default", "Statement": statements});
                OpOutput::json(
                    json!({"Policy": doc.to_string(), "RevisionId": rec.body["RevisionId"]}),
                )
            }
            _ => {
                let sid = input.param("StatementId").unwrap_or_default();
                let mut statements = rec.body["_policy"].as_array().cloned().unwrap_or_default();
                let before = statements.len();
                statements.retain(|s| s["Sid"] != sid || s["Resource"] != arn);
                if statements.len() == before {
                    return Err(not_found(format!(
                        "Statement {sid} is not found in resource policy."
                    )));
                }
                let mut body = rec.body.clone();
                body["_policy"] = json!(statements);
                self.save(ctx, rec, body)?;
                OpOutput::empty(204)
            }
        })
    }
}

/// A key id that routes the function's own SDK calls to the invoking sandbox: the caller's,
/// or the sandbox's derived key for invocations from triggers.
fn sandbox_key(ctx: &RequestContext, input: &OpInput) -> String {
    if let Some(k) = input
        .header("authorization")
        .and_then(|a| a.split("Credential=").nth(1))
        .and_then(|c| c.split('/').next())
    {
        return k.to_string();
    }
    if ctx.sandbox == mcle_sdk::SandboxId::default() {
        "test".into()
    } else {
        format!("MCLESBX{}", ctx.sandbox.0.to_ascii_uppercase())
    }
}

fn timed_out_payload(out: &Outcome, host: &Host) -> Bytes {
    if out.error.as_deref() == Some("Sandbox.Timedout") {
        let msg = serde_json::from_slice::<Value>(&out.payload)
            .ok()
            .and_then(|v| v["errorMessage"].as_str().map(str::to_string))
            .unwrap_or_default();
        let at = now_iso(host);
        return Bytes::from(
            json!({"errorType": "Sandbox.Timedout", "errorMessage": format!("{at} {} {msg}", out.request_id)}).to_string(),
        );
    }
    out.payload.clone()
}

/// The last 4 KB of the invocation log, framed as Lambda frames it.
fn tail(out: &Outcome, cfg: &Value, inv: &Invocation) -> String {
    let version = inv
        .env
        .get("AWS_LAMBDA_FUNCTION_VERSION")
        .cloned()
        .unwrap_or_default();
    let ms = out.duration.as_secs_f64() * 1000.0;
    let log = format!(
        "START RequestId: {id} Version: {version}\n{logs}END RequestId: {id}\nREPORT RequestId: {id}\tDuration: {ms:.2} ms\tBilled Duration: {billed} ms\tMemory Size: {mem} MB\tMax Memory Used: {mem} MB\t\n",
        id = out.request_id,
        logs = out.logs,
        billed = ms.ceil() as u64,
        mem = cfg["MemorySize"].as_u64().unwrap_or(128),
    );
    let bytes = log.as_bytes();
    B64.encode(&bytes[bytes.len().saturating_sub(4096)..])
}

#[async_trait::async_trait]
impl ServiceFacade for Facade {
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

    fn restored(&self, sandboxes: &[SandboxId]) {
        self.0.restart_pollers(sandboxes);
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
        let lam = &self.0;
        lam.ensure_pollers(&ctx.sandbox);
        if meta.name.contains("EventSourceMapping") {
            let _records = lam.records.lock().unwrap_or_else(|e| e.into_inner());
            return lam.esm_op(ctx, meta.name, &input);
        }
        let resource = input.param("Resource").unwrap_or_default();
        if resource.contains(":code-signing-config:") {
            let arn = mcle_sdk::util::percent_decode(resource);
            return lam.signing_tags(ctx, meta.name, &arn, &input);
        }
        if meta.name.contains("CodeSigningConfig") {
            let _records = lam.records.lock().unwrap_or_else(|e| e.into_inner());
            return lam.signing_op(ctx, meta.name, &input);
        }
        if meta.name.contains("ProvisionedConcurrency") {
            let _records = lam.records.lock().unwrap_or_else(|e| e.into_inner());
            return lam.provisioned_op(ctx, meta.name, &input);
        }
        if meta.name.ends_with("ResourcePolicy") {
            let _records = lam.records.lock().unwrap_or_else(|e| e.into_inner());
            return lam.resource_policy_op(ctx, meta.name, &input);
        }
        if meta.name.contains("Layer") {
            let _records = lam.records.lock().unwrap_or_else(|e| e.into_inner());
            return lam.layer_op(ctx, meta.name, &input);
        }
        if meta.crud.is_none() {
            return lam.custom(ctx, meta.name, &input).await;
        }
        lam.crud(ctx, meta, input)
    }
}

impl Lambda {
    fn crud(
        &self,
        ctx: &RequestContext,
        meta: &'static OpMeta,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        match meta.name {
            "CreateFunction" => {
                let code = input.body["Code"].clone();
                let image = !code["ImageUri"].is_null() || input.body["PackageType"] == "Image";
                if !image && (input.body["Runtime"].is_null() || input.body["Handler"].is_null()) {
                    return Err(invalid("Runtime and Handler are mandatory parameters for functions created with deployment packages."));
                }
                let signing = input.body["CodeSigningConfigArn"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                self.check_signing(ctx, &signing, image)?;
                let mut fields = Map::new();
                self.apply_code(ctx, &code, &mut fields)?;
                if let Some(o) = input.body.as_object_mut() {
                    o.extend(fields);
                    if o.remove("CodeSigningConfigArn").is_some() {
                        o.insert(
                            "_CodeSigningConfig".into(),
                            json!({"CodeSigningConfigArn": signing}),
                        );
                    }
                }
                let runtime = input.body["Runtime"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                self.apply_layers(ctx, &mut input.body, &runtime)?;
                let publish = input.body["Publish"] == true;
                let name = input.body["FunctionName"].as_str().map(|n| parse_name(n).0);
                let out = self.generic.serve_now(ctx, meta, input)?;
                if let (true, Some(name)) = (publish, name) {
                    let rec = self.record(ctx, &name)?;
                    return Ok(OpOutput::json_status(
                        201,
                        self.publish(ctx, rec, None, None)?,
                    ));
                }
                Ok(out)
            }
            "UpdateFunctionConfiguration" => {
                let name = input.param("FunctionName").map(|n| parse_name(n).0);
                if !input.body["Layers"].is_null() {
                    let runtime = match input.body["Runtime"].as_str() {
                        Some(r) => r.to_string(),
                        None => {
                            let rec = self.record(ctx, name.as_deref().unwrap_or_default())?;
                            rec.body["Runtime"].as_str().unwrap_or_default().to_string()
                        }
                    };
                    self.apply_layers(ctx, &mut input.body, &runtime)?;
                }
                let out = self.generic.serve_now(ctx, meta, input)?;
                if let Some(name) = name {
                    if let Ok(rec) = self.record(ctx, &name) {
                        Functions::of(&self.host).evict(&self.pool_prefix(ctx, &rec));
                    }
                }
                Ok(out)
            }
            "GetRuntimeManagementConfig" | "GetFunctionRecursionConfig" => {
                let (rec, _) = self.target(ctx, &input)?;
                let arn = rec.body["FunctionArn"].clone();
                if meta.name == "GetFunctionRecursionConfig" {
                    let v = rec.body["_Recursion"]["RecursiveLoop"]
                        .as_str()
                        .unwrap_or("Terminate");
                    return Ok(OpOutput::json(json!({"RecursiveLoop": v})));
                }
                let mut cfg = match &rec.body["_RuntimeManagement"] {
                    Value::Object(o) => Value::Object(o.clone()),
                    _ => json!({"UpdateRuntimeOn": "Auto"}),
                };
                cfg["FunctionArn"] = arn;
                Ok(OpOutput::json(cfg))
            }
            _ => self.generic.serve_now(ctx, meta, input),
        }
    }
}

impl Lambda {
    pub(crate) fn origin(&self, sb: &SandboxId) -> mcle_runtime::Origin {
        mcle_runtime::Origin {
            sandbox: sb.clone(),
            cloud: CloudId::AWS,
            service: "lambda",
            time: self.host.clock.now(),
        }
    }
}

impl Inspector for Facade {
    fn invocations(&self, sb: &SandboxId) -> Vec<(String, InspectedInvocation)> {
        mcle_runtime::Functions::of(&self.0.host)
            .history(&CloudId::AWS, "lambda", sb)
            .into_iter()
            .map(|i| (function_name(&i.function), i))
            .collect()
    }

    fn forget(&self, sb: Option<&SandboxId>) {
        mcle_runtime::Functions::of(&self.0.host).forget_history(&CloudId::AWS, "lambda", sb);
    }
}

/// The function's name in an ARN, which may carry a version after it.
fn function_name(arn: &str) -> String {
    let tail = arn.split_once(":function:").map_or(arn, |(_, t)| t);
    tail.split(':').next().unwrap_or_default().to_string()
}
