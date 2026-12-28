//! The functions of a function app, read from the package its Kudu endpoint received.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_cloud_azure::sas::key;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, Host, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

/// Written by the Azure Functions host service on each deployment.
const CODE_NS: &str = "azure-functions-code";

struct Function {
    name: String,
    route: String,
    config: Value,
}

/// The largest source file searched for functions.
const MAX_SOURCE: usize = 64 << 20;

/// Functions declared by `function.json` folders, the Python v2 decorators, or Node v4
/// `app.http` registrations.
fn functions(zip: &[u8]) -> Vec<Function> {
    let mut out = Vec::new();
    let source = |name: &str| {
        name.ends_with("/function.json") || [".py", ".js", ".mjs"].iter().any(|x| name.ends_with(x))
    };
    // One file at a time: a package can unpack to far more than it is worth holding.
    let read = mcle_runtime::zip::for_each(zip, MAX_SOURCE, source, |e| {
        let text = String::from_utf8_lossy(&e.data);
        if let Some(dir) = e.name.strip_suffix("/function.json") {
            let config: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            let trig = config["bindings"]
                .as_array()
                .and_then(|b| b.iter().find(|b| b["type"] == "httpTrigger").cloned())
                .unwrap_or(Value::Null);
            out.push(Function {
                name: dir.to_string(),
                route: trig["route"].as_str().unwrap_or(dir).to_string(),
                config,
            });
        } else if e.name.ends_with(".py") {
            for (route, rest) in calls(&text, "@app.route(") {
                let name = rest
                    .lines()
                    .find_map(|l| l.trim().strip_prefix("def "))
                    .and_then(|l| l.split('(').next())
                    .unwrap_or(&route)
                    .to_string();
                out.push(Function {
                    route: if route.is_empty() { name.clone() } else { route },
                    name,
                    config: json!({"bindings": [{"type": "httpTrigger", "direction": "IN", "name": "req"}]}),
                });
            }
        } else if e.name.ends_with(".js") || e.name.ends_with(".mjs") {
            for (name, _) in calls(&text, "app.http(") {
                out.push(Function {
                    route: name.clone(),
                    name,
                    config: json!({"bindings": [{"type": "httpTrigger", "direction": "in", "name": "request"}]}),
                });
            }
        }
    });
    if read.is_err() {
        return Vec::new();
    }
    out
}

/// The first string argument (or `route=` keyword) of each `call` in `src`, and the text after it.
fn calls<'a>(src: &'a str, call: &str) -> Vec<(String, &'a str)> {
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(i) = rest.find(call) {
        let after = &rest[i + call.len()..];
        let args = after.split(')').next().unwrap_or_default();
        let lit = args
            .find("route=")
            .map(|r| &args[r + 6..])
            .or_else(|| (!call.starts_with('@')).then_some(args))
            .and_then(|a| {
                let a = a.trim_start();
                let q = a.chars().next().filter(|c| *c == '"' || *c == '\'')?;
                a[1..].split(q).next()
            })
            .unwrap_or_default();
        out.push((lit.to_string(), after));
        rest = after;
    }
    out
}

/// The keys that were set on a site, kept beside the generated ones.
const KEY_NS: &str = "azure-web-keys";

/// Exchanges the deployed code and set keys of two slots.
pub fn swap(host: &Host, ctx: &RequestContext, a: &str, b: &str) -> Result<(), CloudError> {
    let (a, b) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
    let code = |site: &str| host.state.get(CODE_NS, &ctx.sandbox, site);
    let (first, second) = (code(&a), code(&b));
    for (site, value) in [(&a, second), (&b, first)] {
        match value {
            Some(v) => {
                host.state.put(CODE_NS, &ctx.sandbox, site, v);
            }
            None => {
                host.state.delete(CODE_NS, &ctx.sandbox, site);
            }
        }
    }
    Ok(())
}

fn add(keys: &mut Value, set: &Value) {
    if let (Some(keys), Some(set)) = (keys.as_object_mut(), set.as_object()) {
        keys.extend(set.clone());
    }
}

fn host_keys(host: &Host, ctx: &RequestContext, site: &str) -> Value {
    let stored = host
        .state
        .get(KEY_NS, &ctx.sandbox, site)
        .unwrap_or_default();
    let mut functions = json!({"default": key(&format!("{site}/default"), 5)});
    add(&mut functions, &stored["functionKeys"]);
    let mut system = json!({});
    add(&mut system, &stored["systemKeys"]);
    let master = stored["masterKey"]["master"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| key(&format!("{site}/master"), 5));
    json!({"masterKey": master, "functionKeys": functions, "systemKeys": system})
}

fn function_keys(host: &Host, ctx: &RequestContext, site: &str, name: &str) -> Value {
    let stored = host
        .state
        .get(KEY_NS, &ctx.sandbox, site)
        .unwrap_or_default();
    let mut keys = json!({"default": key(&format!("{site}/{name}/default"), 5)});
    let scope = format!("functions/{}", name.to_ascii_lowercase());
    add(&mut keys, &stored[&scope]);
    keys
}

/// Serves the function operations of the web service; `None` for any other operation.
pub fn serve(
    host: &Host,
    ctx: &RequestContext,
    op: &str,
    site: &str,
    body: &Value,
    input: &OpInput,
) -> Result<Option<OpOutput>, CloudError> {
    let app = site.rsplit('/').next().unwrap_or_default();
    let lower = site.to_ascii_lowercase();
    let deployed = || {
        host.state
            .get(CODE_NS, &ctx.sandbox, &lower)
            .and_then(|v| v["zip"].as_str().and_then(|s| B64.decode(s).ok()))
            .map(|z| functions(&z))
            .unwrap_or_default()
    };
    let language = body["properties"]["siteConfig"]["linuxFxVersion"]
        .as_str()
        .and_then(|l| l.split('|').next())
        .unwrap_or("node")
        .to_ascii_lowercase();
    let envelope = |f: &Function| {
        json!({
            "id": format!("{site}/functions/{}", f.name),
            "name": format!("{app}/{}", f.name),
            "type": "Microsoft.Web/sites/functions",
            "properties": {
                "name": f.name,
                "function_app_id": site,
                "config": f.config,
                "invoke_url_template": format!("https://{app}.azurewebsites.net/api/{}", f.route),
                "language": language,
                "isDisabled": false,
                "test_data": "",
                "href": format!("https://{app}.scm.azurewebsites.net/admin/functions/{}", f.name),
            },
        })
    };
    Ok(Some(match op {
        "WebApps_ListFunctions" => {
            let list: Vec<Value> = deployed().iter().map(envelope).collect();
            OpOutput::json(json!({ "value": list }))
        }
        "WebApps_GetFunction" => {
            let name = input.param("functionName").unwrap_or_default();
            let f = deployed()
                .into_iter()
                .find(|f| f.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| {
                    CloudError::new(
                        ErrorKind::NotFound,
                        format!("Error retrieving function '{name}'."),
                    )
                    .with_code("NotFound")
                })?;
            OpOutput::json(envelope(&f))
        }
        "WebApps_ListHostKeys" => OpOutput::json(host_keys(host, ctx, &lower)),
        "WebApps_ListFunctionKeys" | "WebApps_ListFunctionSecrets" => {
            let name = input.param("functionName").unwrap_or_default();
            let keys = function_keys(host, ctx, &lower, name);
            if op.ends_with("Secrets") {
                OpOutput::json(json!({
                    "key": keys["default"],
                    "trigger_url": format!("https://{app}.azurewebsites.net/api/{name}"),
                }))
            } else {
                OpOutput::json(json!({"name": name, "properties": keys}))
            }
        }
        "WebApps_CreateOrUpdateHostSecret"
        | "WebApps_DeleteHostSecret"
        | "WebApps_CreateOrUpdateFunctionSecret"
        | "WebApps_DeleteFunctionSecret" => {
            let name = input.param("keyName").unwrap_or_default();
            let scope = match input.param("functionName") {
                Some(function) => format!("functions/{}", function.to_ascii_lowercase()),
                None => match input.param("keyType").unwrap_or_default() {
                    k @ ("functionKeys" | "systemKeys" | "masterKey") => k.to_string(),
                    _ => {
                        return Err(CloudError::invalid(
                            "keyType must be functionKeys, systemKeys or masterKey.",
                        )
                        .with_code("BadRequest"))
                    }
                },
            };
            let mut stored = host
                .state
                .get(KEY_NS, &ctx.sandbox, &lower)
                .unwrap_or_else(|| json!({}));
            if op.contains("Delete") {
                let found = stored[&scope]
                    .as_object_mut()
                    .and_then(|o| o.remove(name))
                    .is_some();
                if !found {
                    return Err(CloudError::not_found(format!("Cannot find key {name}."))
                        .with_code("NotFound"));
                }
                host.state.put(KEY_NS, &ctx.sandbox, &lower, stored);
                return Ok(Some(OpOutput::empty(204)));
            }
            // Python sends the key's fields at the top level or under `properties`.
            let sent = if input.body["properties"].is_object() {
                &input.body["properties"]
            } else {
                &input.body
            };
            let value = match sent["value"].as_str().filter(|v| !v.is_empty()) {
                Some(v) => v.to_string(),
                None => key(&format!("{lower}/{scope}/{name}"), 7),
            };
            if !stored[&scope].is_object() {
                stored[&scope] = json!({});
            }
            stored[&scope][name] = json!(value);
            host.state.put(KEY_NS, &ctx.sandbox, &lower, stored);
            OpOutput::json(json!({"name": name, "value": value}))
        }
        "WebApps_SyncFunctionTriggers" => OpOutput::empty(204),
        _ => return Ok(None),
    }))
}
