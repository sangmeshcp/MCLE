//! OpenAPI 2.0 and 3.0 import and export of REST APIs.

use crate::patch::members;
use crate::{bad_request, models, set_paths, sibling_conflict, validate, ApiGateway};
use mcle_cloud_aws::openapi;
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
const EXTENSIONS: [&str; 11] = [
    "any-method",
    "integration",
    "authorizer",
    "authtype",
    "request-validator",
    "request-validators",
    "binary-media-types",
    "api-key-source",
    "gateway-responses",
    "documentation",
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

fn model_name(schema: &Value) -> Option<String> {
    let r = schema["$ref"].as_str()?;
    r.rsplit('/').next().map(|n| n.replace(['-', '_', '.'], ""))
}

fn upper(v: &Value) -> Value {
    v.as_str()
        .map_or(Value::Null, |s| json!(s.to_ascii_uppercase()))
}

impl ApiGateway {
    /// The schema of a request or response body, as the name of a model. An inline schema
    /// becomes a model of its own.
    fn model_of(&self, doc: &mut Value, schema: &Value, hint: &str) -> String {
        if let Some(name) = model_name(schema) {
            return name;
        }
        let name: String = hint.chars().filter(char::is_ascii_alphanumeric).collect();
        doc["models"][&name] = json!({"id": self.id(6), "name": name,
            "contentType": "application/json", "schema": schema.to_string()});
        name
    }

    fn import_models(&self, doc: &mut Value, spec: &Value) {
        let schemas = spec["components"]["schemas"]
            .as_object()
            .or_else(|| spec["definitions"].as_object());
        for (name, schema) in schemas.into_iter().flatten() {
            let name = name.replace(['-', '_', '.'], "");
            doc["models"][&name] = json!({"id": self.id(6), "name": name,
                "contentType": "application/json", "schema": schema.to_string()});
        }
    }

    /// Authorizers by the name of their security scheme, and the scheme that asks for a key.
    fn import_security(
        &self,
        doc: &mut Value,
        spec: &Value,
    ) -> Result<(Map<String, Value>, Vec<String>), CloudError> {
        let schemes = spec["components"]["securitySchemes"]
            .as_object()
            .or_else(|| spec["securityDefinitions"].as_object());
        let mut authorizers = Map::new();
        let mut keys = Vec::new();
        for (name, scheme) in schemes.into_iter().flatten() {
            let custom = &scheme["x-amazon-apigateway-authorizer"];
            let kind = scheme["x-amazon-apigateway-authtype"].as_str();
            if custom.is_object() {
                let mut a = members(custom);
                if let Some(t) = a.get("type").map(upper) {
                    a.insert("type".into(), t);
                }
                a.insert("name".into(), json!(name));
                if a.get("type").is_some_and(|t| t == "TOKEN") {
                    let header = scheme["name"].as_str().unwrap_or("Authorization");
                    a.entry("identitySource")
                        .or_insert_with(|| json!(format!("method.request.header.{header}")));
                }
                a.insert("authType".into(), json!("custom"));
                validate::authorizer(&a)?;
                let id = self.id(6);
                a.insert("id".into(), json!(id));
                doc["authorizers"][&id] = Value::Object(a);
                authorizers.insert(name.clone(), json!(id));
            } else if scheme["type"] == "apiKey" && scheme["name"] == "x-api-key" {
                keys.push(name.clone());
            } else {
                return Err(bad_request(format!(
                    "MCLE does not support the security scheme {name} ({})",
                    kind.unwrap_or("without an authorizer")
                )));
            }
        }
        Ok((authorizers, keys))
    }

    fn import_integration(
        &self,
        ctx: &RequestContext,
        source: &Value,
        resource: &str,
    ) -> Result<Value, CloudError> {
        let mut b = members(source);
        let responses = b.remove("responses");
        for k in ["type", "passthroughBehavior"] {
            if let Some(v) = b.get(k).map(upper) {
                b.insert(k.into(), v);
            }
        }
        b.entry("connectionType").or_insert(json!("INTERNET"));
        b.entry("passthroughBehavior")
            .or_insert(json!("WHEN_NO_MATCH"));
        b.entry("timeoutInMillis").or_insert(json!(29000));
        b.entry("cacheNamespace").or_insert(json!(resource));
        validate::integration(&b, &ctx.public_base_url)?;
        b.entry("cacheKeyParameters").or_insert(json!([]));
        let mut answers = Map::new();
        for (pattern, response) in responses
            .as_ref()
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            let mut r = members(response);
            let status = match &response["statusCode"] {
                Value::Number(n) => n.to_string(),
                s => s.as_str().unwrap_or_default().to_string(),
            };
            r.insert("statusCode".into(), json!(status));
            if pattern != "default" {
                r.insert("selectionPattern".into(), json!(pattern));
            }
            validate::integration_response(&r)?;
            answers.insert(status, Value::Object(r));
        }
        if !answers.is_empty() {
            b.insert("integrationResponses".into(), Value::Object(answers));
        }
        Ok(Value::Object(b))
    }

    #[allow(clippy::too_many_arguments)]
    fn import_method(
        &self,
        ctx: &RequestContext,
        doc: &mut Value,
        spec: &Value,
        op: &Value,
        shared: &[Value],
        http: &str,
        resource: &str,
        security: &(Map<String, Value>, Vec<String>),
    ) -> Result<Value, CloudError> {
        let mut m = Map::new();
        m.insert("httpMethod".into(), json!(http));
        m.insert("authorizationType".into(), json!("NONE"));
        m.insert("apiKeyRequired".into(), json!(false));
        if let Some(name) = op["operationId"].as_str() {
            m.insert("operationName".into(), json!(name));
        }
        let required = op
            .get("security")
            .or_else(|| spec.get("security"))
            .and_then(Value::as_array);
        for scheme in required
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
            .flat_map(Map::keys)
        {
            if let Some(id) = security.0.get(scheme) {
                m.insert("authorizationType".into(), json!("CUSTOM"));
                m.insert("authorizerId".into(), id.clone());
            } else if security.1.contains(scheme) {
                m.insert("apiKeyRequired".into(), json!(true));
            } else {
                return Err(bad_request(format!("Unknown security scheme {scheme}")));
            }
        }
        let mut parameters = Map::new();
        let mut request_models = Map::new();
        let own = op["parameters"].as_array().into_iter().flatten();
        for p in shared.iter().chain(own) {
            let p = deref(spec, p);
            let name = p["name"].as_str().unwrap_or_default();
            let place = match p["in"].as_str().unwrap_or_default() {
                "path" => "path",
                "query" => "querystring",
                "header" => "header",
                "body" => {
                    let model =
                        self.model_of(doc, &p["schema"], &format!("{name}{resource}{http}"));
                    request_models.insert("application/json".into(), json!(model));
                    continue;
                }
                other => return Err(bad_request(format!("Unsupported parameter place {other}"))),
            };
            parameters.insert(
                format!("method.request.{place}.{name}"),
                json!(p["required"] == true),
            );
        }
        let content = deref(spec, &op["requestBody"])["content"].as_object();
        for (kind, media) in content.into_iter().flatten() {
            if media["schema"].is_object() {
                let model = self.model_of(doc, &media["schema"], &format!("{resource}{http}Body"));
                request_models.insert(kind.clone(), json!(model));
            }
        }
        if !parameters.is_empty() {
            m.insert("requestParameters".into(), Value::Object(parameters));
        }
        if !request_models.is_empty() {
            m.insert("requestModels".into(), Value::Object(request_models));
        }
        let validator = op
            .get("x-amazon-apigateway-request-validator")
            .or_else(|| spec.get("x-amazon-apigateway-request-validator"))
            .and_then(Value::as_str);
        if let Some(name) = validator {
            let id = doc["validators"]
                .as_object()
                .into_iter()
                .flatten()
                .find(|(_, v)| v["name"] == name)
                .map(|(id, _)| id.clone())
                .ok_or_else(|| bad_request(format!("Unknown request validator {name}")))?;
            m.insert("requestValidatorId".into(), json!(id));
        }
        validate::method(&m, doc)?;

        let mut responses = Map::new();
        for (status, response) in op["responses"].as_object().into_iter().flatten() {
            if status.parse::<u16>().is_err() {
                continue;
            }
            let response = deref(spec, response);
            let mut r = Map::new();
            r.insert("statusCode".into(), json!(status));
            let headers: Map<String, Value> = response["headers"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(h, _)| (format!("method.response.header.{h}"), json!(false)))
                .collect();
            if !headers.is_empty() {
                r.insert("responseParameters".into(), Value::Object(headers));
            }
            let mut out_models = Map::new();
            for (kind, media) in response["content"].as_object().into_iter().flatten() {
                if media["schema"].is_object() {
                    let hint = format!("{resource}{http}{status}");
                    out_models.insert(
                        kind.clone(),
                        json!(self.model_of(doc, &media["schema"], &hint)),
                    );
                }
            }
            if response["schema"].is_object() {
                let hint = format!("{resource}{http}{status}");
                out_models.insert(
                    "application/json".into(),
                    json!(self.model_of(doc, &response["schema"], &hint)),
                );
            }
            if !out_models.is_empty() {
                r.insert("responseModels".into(), Value::Object(out_models));
            }
            responses.insert(status.clone(), Value::Object(r));
        }
        if !responses.is_empty() {
            m.insert("methodResponses".into(), Value::Object(responses));
        }
        if let Some(i) = op.get("x-amazon-apigateway-integration") {
            m.insert(
                "methodIntegration".into(),
                self.import_integration(ctx, deref(spec, i), resource)?,
            );
        }
        Ok(Value::Object(m))
    }

    /// Adds the definition in `spec` to `doc`, replacing methods it names.
    fn merge_definition(
        &self,
        ctx: &RequestContext,
        doc: &mut Value,
        spec: &Value,
    ) -> Result<(), CloudError> {
        if spec["swagger"] != "2.0"
            && !spec["openapi"]
                .as_str()
                .is_some_and(|v| v.starts_with("3."))
        {
            return Err(bad_request(
                "Only OpenAPI 2.0 (Swagger) and 3.x definitions are supported",
            ));
        }
        check_extensions(spec)?;
        let api = &mut doc["api"];
        for (from, to) in [
            ("title", "name"),
            ("description", "description"),
            ("version", "version"),
        ] {
            if let Some(v) = spec["info"][from].as_str() {
                api[to] = json!(v);
            }
        }
        if let Some(v) = spec.get("x-amazon-apigateway-binary-media-types") {
            api["binaryMediaTypes"] = v.clone();
        }
        if let Some(v) = spec.get("x-amazon-apigateway-api-key-source") {
            api["apiKeySource"] = v.clone();
        }
        validate::rest_api(&members(&doc["api"]))?;
        self.import_models(doc, spec);
        let validators = spec["x-amazon-apigateway-request-validators"].as_object();
        for (name, v) in validators.into_iter().flatten() {
            let id = self.id(6);
            doc["validators"][&id] = json!({"id": id, "name": name,
                "validateRequestBody": v["validateRequestBody"] == true,
                "validateRequestParameters": v["validateRequestParameters"] == true});
        }
        let security = self.import_security(doc, spec)?;
        let responses = spec["x-amazon-apigateway-gateway-responses"].as_object();
        for (kind, r) in responses.into_iter().flatten() {
            let response = crate::extras::gateway_response(kind, r)?;
            doc["gatewayResponses"][kind] = response;
        }

        let mut resources = doc["resources"].as_object().cloned().unwrap_or_default();
        let root = resources
            .iter()
            .find(|(_, r)| r["parentId"].is_null())
            .map(|(id, _)| id.clone())
            .unwrap_or_default();
        for (path, item) in spec["paths"].as_object().into_iter().flatten() {
            let mut at = root.clone();
            for part in path.split('/').filter(|p| !p.is_empty()) {
                let child = resources
                    .iter()
                    .find(|(_, r)| r["parentId"] == at.as_str() && r["pathPart"] == part)
                    .map(|(id, _)| id.clone());
                at = match child {
                    Some(id) => id,
                    None => {
                        validate::path_part(part)?;
                        if sibling_conflict(&resources, &at, part, "") {
                            return Err(bad_request(format!(
                                "The path {path} has a variable beside another variable"
                            )));
                        }
                        let id = self.id(6);
                        resources.insert(
                            id.clone(),
                            json!({"id": id, "parentId": at, "pathPart": part}),
                        );
                        id
                    }
                };
            }
            let shared = item["parameters"].as_array().cloned().unwrap_or_default();
            for (key, http) in METHODS {
                let Some(op) = item.get(key) else { continue };
                let method =
                    self.import_method(ctx, doc, spec, op, &shared, http, &at, &security)?;
                if let Some(r) = resources.get_mut(&at) {
                    r["resourceMethods"][http] = method;
                }
            }
        }
        set_paths(&mut resources);
        doc["resources"] = Value::Object(resources);
        Ok(())
    }

    fn definition(&self, input: &OpInput) -> Result<Value, CloudError> {
        if input.query("basepath").is_some_and(|v| v != "ignore") {
            return Err(bad_request("MCLE supports basepath=ignore only"));
        }
        openapi::parse(&input.raw).map_err(|e| bad_request(format!("Invalid OpenAPI input: {e}")))
    }

    pub(crate) fn import_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let spec = self.definition(input)?;
        let (id, root) = match op {
            "ImportRestApi" => (self.id(10), self.id(10)),
            _ => {
                let id = input.param("restApiId").unwrap_or_default();
                let old = self.load(ctx, id)?;
                let root = old["api"]["rootResourceId"].as_str().unwrap_or_default();
                (id.to_string(), root.to_string())
            }
        };
        let mode = input.query("mode").unwrap_or("merge");
        if op == "PutRestApi" && !matches!(mode, "merge" | "overwrite") {
            return Err(bad_request("mode must be merge or overwrite"));
        }
        let mut doc = if op == "ImportRestApi" {
            if spec["info"]["title"].as_str().is_none_or(str::is_empty) {
                return Err(bad_request("The definition has no info.title"));
            }
            json!({
                "kind": "REST",
                "api": {"id": id, "createdDate": self.now(), "rootResourceId": root,
                        "apiStatus": "AVAILABLE", "apiKeySource": "HEADER",
                        "disableExecuteApiEndpoint": false,
                        "endpointConfiguration": {"types": ["EDGE"], "ipAddressType": "ipv4"}},
                "resources": {}, "authorizers": {}, "deployments": {}, "stages": {},
                "validators": {},
            })
        } else {
            self.load(ctx, &id)?
        };
        if op == "ImportRestApi" || mode == "overwrite" {
            doc["resources"] = json!({});
            doc["resources"][&root] = json!({"id": root, "path": "/"});
            doc["authorizers"] = json!({});
            doc["validators"] = json!({});
            doc["gatewayResponses"] = json!({});
            doc["models"] = json!({});
            models::defaults(&mut doc);
        }
        if let Some(types) = input.query("endpointConfigurationTypes") {
            doc["api"]["endpointConfiguration"] =
                json!({"types": [types], "ipAddressType": "ipv4"});
        }
        self.merge_definition(ctx, &mut doc, &spec)?;
        self.save(ctx, &doc);
        let status = if op == "ImportRestApi" { 201 } else { 200 };
        Ok(OpOutput::json_status(status, doc["api"].clone()))
    }

    /// `GetExport`: the API as deployed to a stage.
    pub(crate) fn export(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let doc = self.load(ctx, input.param("restApiId").unwrap_or_default())?;
        let stage = input.param("stageName").unwrap_or_default();
        let kind = input.param("exportType").unwrap_or_default();
        let swagger = match kind {
            "swagger" => true,
            "oas30" => false,
            _ => return Err(bad_request("exportType must be swagger or oas30")),
        };
        let accept = input.header("accept").unwrap_or("application/json");
        if accept.contains("yaml") {
            return Err(bad_request("MCLE exports JSON only"));
        }
        let deployment = doc["stages"][stage]["deploymentId"]
            .as_str()
            .ok_or_else(|| crate::not_found("Stage", stage))?;
        let config = &doc["deployments"][deployment]["config"];
        let extensions = input.query("extensions").unwrap_or_default();
        let integrations = matches!(extensions, "integrations" | "apigateway");
        let authorizers = integrations || extensions == "authorizers";

        let schema_root = if swagger {
            "#/definitions/"
        } else {
            "#/components/schemas/"
        };
        let reference = |name: &Value| json!({"$ref": format!("{schema_root}{}", name.as_str().unwrap_or_default())});
        let mut paths = Map::new();
        for r in config["resources"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|r| r.1)
        {
            let mut item = Map::new();
            for (http, m) in r["resourceMethods"].as_object().into_iter().flatten() {
                let Some((key, _)) = METHODS.iter().find(|(_, h)| h == http) else {
                    continue;
                };
                let mut op = Map::new();
                if let Some(n) = m.get("operationName") {
                    op.insert("operationId".into(), n.clone());
                }
                let mut parameters: Vec<Value> = m["requestParameters"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(k, required)| {
                        let (place, name) = k.strip_prefix("method.request.")?.split_once('.')?;
                        let place = if place == "querystring" { "query" } else { place };
                        let mut p = json!({"name": name, "in": place, "required": required == &json!(true)});
                        if swagger {
                            p["type"] = json!("string");
                        } else {
                            p["schema"] = json!({"type": "string"});
                        }
                        Some(p)
                    })
                    .collect();
                for (content, model) in m["requestModels"].as_object().into_iter().flatten() {
                    if swagger {
                        parameters.push(json!({"name": "body", "in": "body", "required": true, "schema": reference(model)}));
                    } else {
                        op.insert(
                            "requestBody".into(),
                            json!({"content": {content: {"schema": reference(model)}}}),
                        );
                    }
                }
                if !parameters.is_empty() {
                    op.insert("parameters".into(), json!(parameters));
                }
                let mut responses = Map::new();
                for (status, response) in m["methodResponses"].as_object().into_iter().flatten() {
                    let mut out = json!({"description": format!("{status} response")});
                    for (param, _) in response["responseParameters"]
                        .as_object()
                        .into_iter()
                        .flatten()
                    {
                        if let Some(h) = param.strip_prefix("method.response.header.") {
                            out["headers"][h] = if swagger {
                                json!({"type": "string"})
                            } else {
                                json!({"schema": {"type": "string"}})
                            };
                        }
                    }
                    for (content, model) in
                        response["responseModels"].as_object().into_iter().flatten()
                    {
                        if swagger {
                            out["schema"] = reference(model);
                        } else {
                            out["content"][content]["schema"] = reference(model);
                        }
                    }
                    responses.insert(status.clone(), out);
                }
                op.insert("responses".into(), Value::Object(responses));
                let mut required = Vec::new();
                if let Some(a) = m["authorizerId"].as_str() {
                    let name = config["authorizers"][a]["name"].as_str().unwrap_or(a);
                    required.push(json!({name: []}));
                }
                if m["apiKeyRequired"] == true {
                    required.push(json!({"api_key": []}));
                }
                if !required.is_empty() {
                    op.insert("security".into(), json!(required));
                }
                let i = &m["methodIntegration"];
                if integrations && i.is_object() {
                    let mut out = members(i);
                    out.remove("cacheNamespace");
                    out.remove("cacheKeyParameters");
                    for k in ["type", "passthroughBehavior"] {
                        if let Some(v) = out.get(k).and_then(Value::as_str) {
                            let v = json!(v.to_ascii_lowercase());
                            out.insert(k.into(), v);
                        }
                    }
                    if let Some(answers) = out.remove("integrationResponses") {
                        let by_pattern: Map<String, Value> = answers
                            .as_object()
                            .into_iter()
                            .flatten()
                            .map(|(_, r)| {
                                let mut r = members(r);
                                let pattern = r
                                    .remove("selectionPattern")
                                    .and_then(|p| p.as_str().map(str::to_string))
                                    .unwrap_or_else(|| "default".into());
                                (pattern, Value::Object(r))
                            })
                            .collect();
                        out.insert("responses".into(), Value::Object(by_pattern));
                    }
                    op.insert("x-amazon-apigateway-integration".into(), Value::Object(out));
                }
                item.insert((*key).to_string(), Value::Object(op));
            }
            if !item.is_empty() {
                paths.insert(
                    r["path"].as_str().unwrap_or("/").to_string(),
                    Value::Object(item),
                );
            }
        }
        let mut schemes = Map::new();
        for a in config["authorizers"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|a| a.1)
        {
            let header = a["identitySource"]
                .as_str()
                .and_then(|s| s.strip_prefix("method.request.header."))
                .unwrap_or("Authorization");
            let mut scheme = json!({"type": "apiKey", "name": header, "in": "header"});
            if authorizers {
                let mut custom = members(a);
                custom.remove("id");
                custom.remove("name");
                custom.remove("authType");
                if let Some(t) = custom.get("type").and_then(Value::as_str) {
                    let t = json!(t.to_ascii_lowercase());
                    custom.insert("type".into(), t);
                }
                scheme["x-amazon-apigateway-authtype"] = json!("custom");
                scheme["x-amazon-apigateway-authorizer"] = Value::Object(custom);
            }
            schemes.insert(a["name"].as_str().unwrap_or_default().into(), scheme);
        }
        if paths
            .values()
            .flat_map(|i| i.as_object())
            .flatten()
            .any(|(_, op)| {
                op["security"]
                    .as_array()
                    .is_some_and(|s| s.iter().any(|s| s.get("api_key").is_some()))
            })
        {
            schemes.insert(
                "api_key".into(),
                json!({"type": "apiKey", "name": "x-api-key", "in": "header"}),
            );
        }
        let schemas: Map<String, Value> = doc["models"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(name, m)| {
                let schema = serde_json::from_str(m["schema"].as_str()?).ok()?;
                Some((name.clone(), schema))
            })
            .collect();
        let mut info = json!({"title": doc["api"]["name"], "version": doc["api"]["version"].as_str().unwrap_or("1.0")});
        if let Some(d) = doc["api"]["description"].as_str() {
            info["description"] = json!(d);
        }
        let mut out = json!({"info": info, "paths": paths});
        if swagger {
            out["swagger"] = json!("2.0");
            out["basePath"] = json!(format!("/{stage}"));
            out["schemes"] = json!(["https"]);
            out["definitions"] = Value::Object(schemas);
            if !schemes.is_empty() {
                out["securityDefinitions"] = Value::Object(schemes);
            }
        } else {
            out["openapi"] = json!("3.0.1");
            out["components"] = json!({"schemas": schemas});
            if !schemes.is_empty() {
                out["components"]["securitySchemes"] = Value::Object(schemes);
            }
        }
        if let Some(types) = doc["api"]["binaryMediaTypes"].as_array() {
            if integrations {
                out["x-amazon-apigateway-binary-media-types"] = json!(types);
            }
        }
        Ok(OpOutput {
            status: 200,
            headers: vec![(
                "content-disposition".into(),
                format!("attachment; filename=\"{kind}.json\""),
            )],
            body: Body::Bytes {
                content_type: "application/json".into(),
                data: out.to_string().into_bytes().into(),
            },
        })
    }
}
