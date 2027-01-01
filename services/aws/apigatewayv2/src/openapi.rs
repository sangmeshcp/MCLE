//! OpenAPI 3.0 import and export of HTTP APIs.

use crate::{bad_request, members, validate, ApiGatewayV2};
use mcle_cloud_aws::{apigw, openapi};
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};

const METHODS: [(&str, &str); 8] = [
    ("get", "GET"),
    ("put", "PUT"),
    ("post", "POST"),
    ("delete", "DELETE"),
    ("options", "OPTIONS"),
    ("head", "HEAD"),
    ("patch", "PATCH"),
    ("x-amazon-apigateway-any-method", "ANY"),
];

const PREFIX: &str = "x-amazon-apigateway-";

/// The extensions MCLE applies; any other one changes behaviour it would not give.
const EXTENSIONS: [&str; 6] = [
    "any-method",
    "cors",
    "integration",
    "integrations",
    "authorizer",
    "importexport-version",
];

fn check_extensions(v: &Value) -> Result<(), CloudError> {
    match v {
        Value::Object(o) => {
            for (k, v) in o {
                if let Some(name) = k.strip_prefix(PREFIX) {
                    if !EXTENSIONS.contains(&name) {
                        return Err(bad_request(format!("MCLE does not support {k}")));
                    }
                }
                check_extensions(v)?;
            }
            Ok(())
        }
        Value::Array(a) => a.iter().try_for_each(check_extensions),
        _ => Ok(()),
    }
}

/// Follows a `$ref` within the document.
fn deref<'a>(spec: &'a Value, v: &'a Value) -> &'a Value {
    v["$ref"]
        .as_str()
        .and_then(|r| r.strip_prefix('#'))
        .and_then(|p| spec.pointer(p))
        .unwrap_or(v)
}

/// Renames the members of `source` that have another name in the API.
fn renamed(source: &Value, names: &[(&str, &str)]) -> Map<String, Value> {
    let mut out = members(source);
    for (from, to) in names {
        if let Some(v) = out.remove(*from) {
            out.insert((*to).to_string(), v);
        }
    }
    out
}

fn upper(v: &mut Map<String, Value>, k: &str) {
    if let Some(s) = v.get(k).and_then(Value::as_str) {
        let s = json!(s.to_ascii_uppercase());
        v.insert(k.to_string(), s);
    }
}

impl ApiGatewayV2 {
    fn import_authorizers(
        &self,
        ctx: &RequestContext,
        doc: &mut Value,
        spec: &Value,
    ) -> Result<Map<String, Value>, CloudError> {
        let mut ids = Map::new();
        let schemes = spec["components"]["securitySchemes"].as_object();
        for (name, scheme) in schemes.into_iter().flatten() {
            let source = &scheme["x-amazon-apigateway-authorizer"];
            if !source.is_object() {
                return Err(bad_request(format!(
                    "MCLE needs x-amazon-apigateway-authorizer on the security scheme {name}"
                )));
            }
            let mut a = renamed(source, &[("type", "authorizerType")]);
            upper(&mut a, "authorizerType");
            if let Some(s) = a.get("identitySource").and_then(Value::as_str) {
                let list: Vec<&str> = s.split(',').map(str::trim).collect();
                a.insert("identitySource".into(), json!(list));
            }
            a.insert("name".into(), json!(name));
            let v = self.put_child(ctx, "Authorizer", doc, None, a)?;
            let id = v["authorizerId"].as_str().unwrap_or_default().to_string();
            ids.insert(name.clone(), json!(id));
            doc["authorizers"][&id] = v;
        }
        Ok(ids)
    }

    /// Replaces the routes, integrations and authorizers of `doc` with those of `spec`.
    fn apply_definition(
        &self,
        ctx: &RequestContext,
        doc: &mut Value,
        spec: &Value,
    ) -> Result<(), CloudError> {
        if !spec["openapi"]
            .as_str()
            .is_some_and(|v| v.starts_with("3.0"))
        {
            return Err(bad_request("HTTP APIs import OpenAPI 3.0 definitions only"));
        }
        check_extensions(spec)?;
        let mut api = Map::new();
        for (from, to) in [
            ("title", "name"),
            ("description", "description"),
            ("version", "version"),
        ] {
            if let Some(v) = spec["info"][from].as_str() {
                api.insert(to.into(), json!(v));
            }
        }
        if api.get("name").is_none_or(|n| n == "") {
            return Err(bad_request("The definition has no info.title"));
        }
        if let Some(cors) = spec.get("x-amazon-apigateway-cors") {
            api.insert("corsConfiguration".into(), cors.clone());
        }
        validate::api(&api, false)?;
        if let Some(o) = doc["api"].as_object_mut() {
            o.extend(api);
        }
        for k in ["routes", "integrations", "authorizers"] {
            doc[k] = json!({});
        }
        let authorizers = self.import_authorizers(ctx, doc, spec)?;
        for (path, item) in spec["paths"].as_object().into_iter().flatten() {
            for (key, method) in METHODS {
                let Some(op) = item.get(key) else { continue };
                let route_key = if path == "/$default" && method == "ANY" {
                    "$default".to_string()
                } else {
                    format!("{method} {path}")
                };
                let mut route = Map::new();
                route.insert("routeKey".into(), json!(route_key));
                if let Some(name) = op["operationId"].as_str() {
                    route.insert("operationName".into(), json!(name));
                }
                let security = op
                    .get("security")
                    .or_else(|| spec.get("security"))
                    .and_then(Value::as_array);
                let wanted = security
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_object)
                    .flatten()
                    .next();
                if let Some((name, scopes)) = wanted {
                    let id = authorizers
                        .get(name)
                        .and_then(Value::as_str)
                        .ok_or_else(|| bad_request(format!("Unknown security scheme {name}")))?;
                    let jwt = doc["authorizers"][id]["authorizerType"] == "JWT";
                    route.insert(
                        "authorizationType".into(),
                        json!(if jwt { "JWT" } else { "CUSTOM" }),
                    );
                    route.insert("authorizerId".into(), json!(id));
                    if scopes.as_array().is_some_and(|s| !s.is_empty()) {
                        route.insert("authorizationScopes".into(), scopes.clone());
                    }
                }
                if let Some(i) = op.get("x-amazon-apigateway-integration") {
                    let mut i = renamed(
                        deref(spec, i),
                        &[
                            ("type", "integrationType"),
                            ("uri", "integrationUri"),
                            ("httpMethod", "integrationMethod"),
                        ],
                    );
                    upper(&mut i, "integrationType");
                    upper(&mut i, "connectionType");
                    let v = self.put_child(ctx, "Integration", doc, None, i)?;
                    let id = v["integrationId"].as_str().unwrap_or_default().to_string();
                    route.insert("target".into(), json!(format!("integrations/{id}")));
                    doc["integrations"][&id] = v;
                }
                let v = self.put_child(ctx, "Route", doc, None, route)?;
                let id = v["routeId"].as_str().unwrap_or_default().to_string();
                doc["routes"][&id] = v;
            }
        }
        Ok(())
    }

    pub(crate) fn import_op(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if input.query("basepath").is_some_and(|v| v != "ignore") {
            return Err(bad_request("MCLE supports basepath=ignore only"));
        }
        let text = input.body["body"].as_str().unwrap_or_default();
        let spec = openapi::parse(text.as_bytes())
            .map_err(|e| bad_request(format!("Unable to parse the definition: {e}")))?;
        let reimport = ctx.op.as_str() == "ReimportApi";
        let mut doc = if reimport {
            let doc = self.load(ctx, input.param("ApiId").unwrap_or_default())?;
            if apigw::is_websocket(&doc["api"]) {
                return Err(bad_request("Only HTTP APIs can be imported"));
            }
            doc
        } else {
            json!({
                "api": {
                    "apiId": self.id(10), "createdDate": self.now(), "protocolType": "HTTP",
                    "routeSelectionExpression": "$request.method $request.path",
                    "apiKeySelectionExpression": "$request.header.x-api-key",
                    "disableExecuteApiEndpoint": false,
                },
                "routes": {}, "integrations": {}, "stages": {}, "deployments": {},
                "authorizers": {},
            })
        };
        self.apply_definition(ctx, &mut doc, &spec)?;
        self.save(ctx, &doc);
        Ok(OpOutput::json_status(201, self.api_view(ctx, &doc)))
    }

    /// `ExportApi`. YAML is answered with JSON, which is valid YAML.
    pub(crate) fn export(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let doc = self.load(ctx, input.param("ApiId").unwrap_or_default())?;
        if apigw::is_websocket(&doc["api"]) {
            return Err(bad_request("Only HTTP APIs can be exported"));
        }
        if input.param("Specification") != Some("OAS30") {
            return Err(bad_request("Specification must be OAS30"));
        }
        let content_type = match input.query("outputType") {
            Some("JSON") => "application/json",
            Some("YAML") => "application/yaml",
            _ => return Err(bad_request("OutputType must be JSON or YAML")),
        };
        let config = match input.query("stageName") {
            None => &doc,
            Some(s) => {
                let stage = doc["stages"]
                    .get(s)
                    .ok_or_else(|| crate::not_found("Stage", s))?;
                if stage["autoDeploy"] == true {
                    &doc
                } else {
                    let d = stage["deploymentId"].as_str().unwrap_or_default();
                    doc["deployments"]
                        .get(d)
                        .map(|d| &d["config"])
                        .ok_or_else(|| bad_request("The stage has no deployment"))?
                }
            }
        };
        let extensions = input.query("includeExtensions") != Some("false");
        let mut paths: Map<String, Value> = Map::new();
        for r in config["routes"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|r| r.1)
        {
            let key = r["routeKey"].as_str().unwrap_or_default();
            let (method, path) = key.split_once(' ').unwrap_or(("ANY", "/$default"));
            let Some((name, _)) = METHODS.iter().find(|(_, m)| *m == method) else {
                continue;
            };
            let mut op = json!({"responses": {"default": {"description": format!("Default response for {key}")}}});
            if let Some(n) = r.get("operationName") {
                op["operationId"] = n.clone();
            }
            let parameters: Vec<Value> = path
                .split('/')
                .filter_map(|p| p.strip_prefix('{')?.strip_suffix('}'))
                .map(|p| {
                    let p = p.trim_end_matches('+');
                    json!({"name": p, "in": "path", "required": true, "schema": {"type": "string"}})
                })
                .collect();
            if !parameters.is_empty() {
                op["parameters"] = json!(parameters);
            }
            if let Some(a) = r["authorizerId"].as_str() {
                let name = config["authorizers"][a]["name"].as_str().unwrap_or(a);
                let scopes = r.get("authorizationScopes").cloned();
                op["security"] = json!([{name: scopes.unwrap_or_else(|| json!([]))}]);
            }
            let integration = r["target"]
                .as_str()
                .and_then(|t| t.strip_prefix("integrations/"))
                .and_then(|i| config["integrations"].get(i));
            if let (true, Some(i)) = (extensions, integration) {
                let mut i = renamed(
                    i,
                    &[
                        ("integrationType", "type"),
                        ("integrationUri", "uri"),
                        ("integrationMethod", "httpMethod"),
                    ],
                );
                i.remove("integrationId");
                i.remove("apiGatewayManaged");
                for k in ["type", "connectionType"] {
                    if let Some(v) = i.get(k).and_then(Value::as_str) {
                        let v = json!(v.to_ascii_lowercase());
                        i.insert(k.into(), v);
                    }
                }
                op["x-amazon-apigateway-integration"] = Value::Object(i);
            }
            let item = paths.entry(path).or_insert_with(|| json!({}));
            item[*name] = op;
        }
        let api = &doc["api"];
        let mut info =
            json!({"title": api["name"], "version": api["version"].as_str().unwrap_or("1")});
        if let Some(d) = api["description"].as_str() {
            info["description"] = json!(d);
        }
        let mut out = json!({"openapi": "3.0.1", "info": info, "paths": paths});
        let mut schemes = Map::new();
        for a in config["authorizers"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|a| a.1)
        {
            let jwt = a["authorizerType"] == "JWT";
            let mut scheme = if jwt {
                json!({"type": "oauth2", "flows": {}})
            } else {
                json!({"type": "apiKey", "name": "Authorization", "in": "header"})
            };
            if extensions {
                let mut custom = renamed(a, &[("authorizerType", "type")]);
                custom.remove("authorizerId");
                custom.remove("name");
                if let Some(t) = custom.get("type").and_then(Value::as_str) {
                    let t = json!(t.to_ascii_lowercase());
                    custom.insert("type".into(), t);
                }
                if let Some(s) = custom.get("identitySource").and_then(Value::as_array) {
                    let joined: Vec<&str> = s.iter().filter_map(Value::as_str).collect();
                    let joined = json!(joined.join(","));
                    custom.insert("identitySource".into(), joined);
                }
                scheme["x-amazon-apigateway-authorizer"] = Value::Object(custom);
            }
            schemes.insert(a["name"].as_str().unwrap_or_default().into(), scheme);
        }
        if !schemes.is_empty() {
            out["components"] = json!({"securitySchemes": schemes});
        }
        if extensions && api["corsConfiguration"].is_object() {
            out["x-amazon-apigateway-cors"] = api["corsConfiguration"].clone();
        }
        Ok(OpOutput {
            status: 200,
            headers: Vec::new(),
            body: Body::Bytes {
                content_type: content_type.into(),
                data: out.to_string().into_bytes().into(),
            },
        })
    }
}
