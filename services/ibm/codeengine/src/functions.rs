use crate::{bad, valid_name, with_etag, CodeEngine, Req};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use bytes::Bytes;
use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict, Kind};
use mcle_runtime::{Flavor, Functions, Invocation};
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

pub(crate) static FUNCTION: Kind = Kind::new("codeengine.function", "Function");

const RUNTIMES: [(&str, &str, &str, bool); 5] = [
    ("nodejs-18", "Node.js 18", "nodejs", false),
    ("nodejs-20", "Node.js 20", "nodejs", true),
    ("nodejs-22", "Node.js 22", "nodejs", false),
    ("python-3.11", "Python 3.11", "python", true),
    ("python-3.12", "Python 3.12", "python", false),
];

const DEFAULTS: [crate::Fill; 8] = [
    ("code_binary", || json!(false)),
    ("managed_domain_mappings", || json!("local_public")),
    ("run_env_variables", || json!([])),
    ("scale_concurrency", || json!(1)),
    ("scale_cpu_limit", || json!("1")),
    ("scale_down_delay", || json!(1)),
    ("scale_max_execution_time", || json!(60)),
    ("scale_memory_limit", || json!("4G")),
];

pub(crate) fn runtimes() -> OpOutput {
    let items: Vec<Value> = RUNTIMES
        .iter()
        .map(|(id, name, family, default)| {
            json!({"id": id, "name": name, "family": family, "default": default,
                   "deprecated": false, "optimized": *default})
        })
        .collect();
    OpOutput::json(json!({ "function_runtimes": items }))
}

/// The code a `data:` reference carries.
fn data_url(r: &str) -> Option<Vec<u8>> {
    let rest = r.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    if meta.ends_with(";base64") {
        B64.decode(data.trim()).ok()
    } else {
        Some(data.as_bytes().to_vec())
    }
}

fn pool_key(ctx: &RequestContext, key: &str) -> String {
    format!("{}|codeengine|{key}", ctx.sandbox.0)
}

impl CodeEngine {
    pub(crate) fn create_function(&self, r: &Req, project: &Value) -> Result<OpOutput, CloudError> {
        let mut v: Map<String, Value> = r.input.body.as_object().cloned().unwrap_or_default();
        let name = v
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !valid_name(&name, 63) {
            return Err(bad(
                "name must be 1-63 lowercase letters, digits or hyphens, starting with a letter",
            ));
        }
        let runtime = v.get("runtime").and_then(Value::as_str).unwrap_or_default();
        if !RUNTIMES.iter().any(|(id, ..)| *id == runtime) {
            return Err(bad(format!("runtime '{runtime}' is not supported")));
        }
        let code = v
            .get("code_reference")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if code.is_empty() {
            return Err(bad("code_reference is required"));
        }
        if code.starts_with("data:") && data_url(code).is_none() {
            return Err(bad("code_reference is not a valid data URL"));
        }
        // No unpacked limit is documented; Lambda's is used.
        if data_url(code)
            .is_some_and(|c| mcle_runtime::zip::too_large(&c, mcle_runtime::zip::MAX_UNPACKED))
        {
            return Err(bad("the code bundle is too large when uncompressed"));
        }
        let binary = !code.starts_with("data:");
        for (k, d) in DEFAULTS {
            if v.get(k).is_none_or(Value::is_null) {
                v.insert(k.into(), d());
            }
        }
        if binary {
            v.insert("code_binary".into(), json!(true));
        }
        let pid = project["id"].as_str().unwrap_or_default();
        let short = &pid[..12];
        let host = format!("{name}.{short}.{}.codeengine.appdomain.cloud", r.region);
        v.insert("id".into(), json!(self.records.uuid()));
        v.insert("project_id".into(), json!(pid));
        v.insert("region".into(), json!(r.region));
        v.insert("resource_type".into(), json!("function_v2"));
        v.insert("created_at".into(), json!(self.records.now()));
        v.insert("entity_tag".into(), json!(self.etag()));
        v.insert(
            "href".into(),
            json!(format!("{}/projects/{pid}/functions/{name}", r.base())),
        );
        v.insert("endpoint".into(), json!(format!("https://{host}")));
        v.insert(
            "endpoint_internal".into(),
            json!(format!("http://{name}.{short}.function.cluster.local")),
        );
        v.insert("status".into(), json!("ready"));
        v.insert("status_details".into(), json!({"reason": "ready"}));
        v.insert("computed_env_variables".into(), json!([
            {"type": "literal", "name": "CE_API_BASE_URL", "value": format!("https://api.{}.codeengine.cloud.ibm.com", r.region)},
            {"type": "literal", "name": "CE_DOMAIN", "value": format!("{}.codeengine.appdomain.cloud", r.region)},
            {"type": "literal", "name": "CE_FUNCTION", "value": name},
            {"type": "literal", "name": "CE_PROJECT_ID", "value": short},
            {"type": "literal", "name": "CE_REGION", "value": r.region},
            {"type": "literal", "name": "CE_SUBDOMAIN", "value": short},
        ]));
        let key = format!("{pid}/{name}");
        if self.records.find(r.ctx, &FUNCTION, &key).is_some() {
            return Err(conflict(format!("Function {name} already exists"))
                .with_code("resource_already_exists"));
        }
        let v = Value::Object(v);
        self.records.create(r.ctx, &FUNCTION, &key, v.clone())?;
        let mut out = with_etag(&v);
        out.status = 201;
        Ok(out)
    }

    pub(crate) fn evict(&self, ctx: &RequestContext, key: &str) {
        Functions::of(&self.host).evict(&pool_key(ctx, key));
    }

    /// The function a `<name>.<project>.<region>.codeengine.appdomain.cloud` host names.
    fn by_host(&self, ctx: &RequestContext, host: &str) -> Result<Value, CloudError> {
        let mut labels = host.split('.');
        let (name, short, region) = (
            labels.next().unwrap_or_default(),
            labels.next().unwrap_or_default(),
            labels.next().unwrap_or_default(),
        );
        self.records
            .all(ctx, &FUNCTION)
            .into_iter()
            .find(|f| {
                f["name"] == name
                    && f["region"] == region
                    && f["project_id"]
                        .as_str()
                        .is_some_and(|p| p.starts_with(short))
            })
            .ok_or_else(|| not_found("Function", name))
    }

    /// Invokes the function at `message.host` with a JSON body, without waiting for it.
    pub(crate) fn invoke_detached(
        self: Arc<Self>,
        ctx: &RequestContext,
        message: &Value,
    ) -> Result<(), CloudError> {
        let host = message["host"].as_str().unwrap_or_default().to_string();
        self.by_host(ctx, &host)?;
        let text = message["body"].as_str().unwrap_or_default().to_string();
        let input = OpInput {
            method: "POST".into(),
            path: "/".into(),
            query: Vec::new(),
            path_params: Vec::new(),
            headers: vec![("content-type".into(), "application/json".into())],
            body: serde_json::from_str(&text).unwrap_or(Value::Null),
            raw: Bytes::from(text),
        };
        let ctx = ctx.clone();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return Ok(());
        };
        runtime.spawn(async move {
            if let Err(e) = self.invoke(&ctx, &input, &host).await {
                tracing::warn!("function {host}: {}", e.message);
            }
        });
        Ok(())
    }

    pub(crate) async fn invoke(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        host: &str,
    ) -> Result<OpOutput, CloudError> {
        let f = self.by_host(ctx, host)?;
        let reference = f["code_reference"].as_str().unwrap_or_default();
        let Some(source) = data_url(reference) else {
            return Err(records::invalid("Functions built from a code bundle in a container registry are not run by the emulator.")
                .with_code("not_supported")
                .with_status(501));
        };
        let runtime = f["runtime"].as_str().unwrap_or_default();
        let (code, files) = if mcle_runtime::zip::is_zip(&source) {
            (Bytes::from(source), Vec::new())
        } else {
            let file = if runtime.starts_with("python") {
                "__main__.py"
            } else {
                "main.js"
            };
            (Bytes::new(), vec![(file.to_string(), Bytes::from(source))])
        };
        let mut f = f.clone();
        let store: mcle_sdk::Store<Value> =
            mcle_sdk::Store::new(self.host.state.clone(), mcle_cloud_ibm::records::NS);
        crate::stores::inject(&store, &ctx.sandbox, &mut f)?;
        let mut env: BTreeMap<String, String> = BTreeMap::new();
        for e in f["computed_env_variables"]
            .as_array()
            .into_iter()
            .chain(f["run_env_variables"].as_array())
            .flatten()
        {
            if let (Some(k), Some(v)) = (e["name"].as_str(), e["value"].as_str()) {
                env.insert(k.into(), v.into());
            }
        }
        let mut has_main = false;
        let listed = mcle_runtime::zip::for_each(
            &code,
            mcle_runtime::zip::MAX_UNPACKED,
            |n| n == "__main__.py",
            |_| has_main = true,
        );
        let main = if !runtime.starts_with("python") {
            "main"
        } else if code.is_empty() || listed.is_ok() && has_main {
            "__main__.py"
        } else {
            "main.py"
        };
        env.insert("MCLE_SOURCE".into(), main.into());
        let pid = f["project_id"].as_str().unwrap_or_default();
        let name = f["name"].as_str().unwrap_or_default();
        let inv = Invocation {
            function: pool_key(ctx, &format!("{pid}/{name}")),
            arn: f["id"].as_str().unwrap_or_default().to_string(),
            request_id: self.records.uuid(),
            runtime: runtime.to_string(),
            handler: f["code_main"].as_str().unwrap_or("main").to_string(),
            flavor: Flavor::OpenWhisk,
            code,
            files,
            env,
            timeout: Duration::from_secs(f["scale_max_execution_time"].as_u64().unwrap_or(60)),
            payload: Bytes::from(params(input).to_string()),
            client_context: None,
            memory_mb: 0,
            image: None,
        };
        let out = Functions::of(&self.host)
            .invoke_in(self.origin(&ctx.sandbox), &inv)
            .await;
        if let Some(e) = &out.error {
            let msg: Value = serde_json::from_str(e).unwrap_or(json!({"errorMessage": e}));
            return Ok(OpOutput::json_status(
                500,
                json!({"error": msg["errorMessage"]}),
            ));
        }
        Ok(response(&out.payload))
    }
}

/// The parameters a function receives: query and JSON body fields, plus the raw request
/// under the `__ce_*` names.
fn params(input: &OpInput) -> Value {
    let mut p = Map::new();
    for (k, v) in &input.query {
        p.insert(k.clone(), json!(v));
    }
    let raw = &input.raw;
    if let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(raw) {
        p.extend(m);
    }
    let headers: Map<String, Value> = input
        .headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), json!(v)))
        .collect();
    let query: Vec<String> = input
        .query
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    p.insert("__ce_method".into(), json!(input.method));
    p.insert(
        "__ce_path".into(),
        json!(input.path.split('?').next().unwrap_or("/")),
    );
    p.insert("__ce_headers".into(), Value::Object(headers));
    p.insert("__ce_query".into(), json!(query.join("&")));
    p.insert(
        "__ce_body".into(),
        json!(match std::str::from_utf8(raw) {
            Ok(s) => s.to_string(),
            Err(_) => B64.encode(raw),
        }),
    );
    Value::Object(p)
}

fn response(payload: &[u8]) -> OpOutput {
    let v: Value = serde_json::from_slice(payload).unwrap_or(Value::Null);
    let shaped = v.as_object().is_some_and(|m| {
        ["statusCode", "headers", "body"]
            .iter()
            .any(|k| m.contains_key(*k))
    });
    if !shaped {
        return OpOutput::json(v);
    }
    let status = v["statusCode"].as_u64().map_or(200, |s| s as u16);
    let mut content_type = String::new();
    let mut headers = Vec::new();
    for (k, x) in v["headers"].as_object().into_iter().flatten() {
        let val = x.as_str().map_or_else(|| x.to_string(), str::to_string);
        if k.eq_ignore_ascii_case("content-type") {
            content_type = val;
        } else {
            headers.push((k.clone(), val));
        }
    }
    let data = match &v["body"] {
        Value::Null => Vec::new(),
        Value::String(s) => s.clone().into_bytes(),
        other => {
            if content_type.is_empty() {
                content_type = "application/json".into();
            }
            other.to_string().into_bytes()
        }
    };
    if content_type.is_empty() {
        content_type = "text/plain; charset=utf-8".into();
    }
    OpOutput {
        status,
        headers,
        body: Body::Bytes {
            content_type,
            data: Bytes::from(data),
        },
    }
}
