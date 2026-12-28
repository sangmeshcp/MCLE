//! `AWS::Serverless::Api` and `HttpApi`, and the implicit APIs that function events declare.

use super::*;

const IMPLICIT_REST: &str = "ServerlessRestApi";
const IMPLICIT_HTTP: &str = "ServerlessHttpApi";

const REST_PROPERTIES: &[&str] = &[
    "StageName",
    "Name",
    "DefinitionBody",
    "Variables",
    "Cors",
    "Description",
    "BinaryMediaTypes",
    "EndpointConfiguration",
    "Tags",
];
const HTTP_PROPERTIES: &[&str] = &[
    "StageName",
    "Name",
    "DefinitionBody",
    "CorsConfiguration",
    "Description",
    "StageVariables",
    "Tags",
];

struct Api {
    id: String,
    http: bool,
    properties: Map<String, Value>,
    condition: Option<Value>,
    paths: Map<String, Value>,
}

impl Api {
    fn stage(&self) -> Value {
        match self.properties.get("StageName") {
            Some(v) => v.clone(),
            None if self.http => json!("$default"),
            None => json!("Prod"),
        }
    }

    fn stage_suffix(&self) -> String {
        self.stage()
            .as_str()
            .unwrap_or_default()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect()
    }
}

pub(super) struct Apis {
    apis: Vec<Api>,
    /// `Globals` for the implicit APIs, `Api` then `HttpApi`.
    globals: (Map<String, Value>, Map<String, Value>),
}

/// The permission that lets one API invoke a function.
pub(super) struct Permission {
    pub id: String,
    pub source: Value,
}

impl Apis {
    pub fn new(rest: Map<String, Value>, http: Map<String, Value>) -> Self {
        Apis {
            apis: Vec::new(),
            globals: (rest, http),
        }
    }

    pub fn declare(&mut self, id: &str, source: &Source, http: bool) -> Result<(), StackError> {
        let known = if http {
            HTTP_PROPERTIES
        } else {
            REST_PROPERTIES
        };
        only(
            id,
            if http { "HttpApi" } else { "Api" },
            &source.properties,
            known,
        )?;
        if !http {
            required(id, &source.properties, "StageName")?;
        }
        if let Some(k) = source
            .rest
            .keys()
            .find(|k| *k != "Condition" && *k != "Metadata")
        {
            return Err(bad(
                id,
                format_args!("MCLE does not support {k} on an API."),
            ));
        }
        self.apis.push(Api {
            id: id.to_string(),
            http,
            properties: source.properties.clone(),
            condition: source.rest.get("Condition").cloned(),
            paths: Map::new(),
        });
        Ok(())
    }

    /// Adds the route of an `Api` or `HttpApi` event.
    pub fn route(
        &mut self,
        function: &str,
        event: &str,
        http: bool,
        p: &Map<String, Value>,
        arn: &Value,
    ) -> Result<Permission, StackError> {
        let id_key = if http { "ApiId" } else { "RestApiId" };
        if http {
            only(
                function,
                "HttpApi event",
                p,
                &[
                    "Path",
                    "Method",
                    "ApiId",
                    "PayloadFormatVersion",
                    "TimeoutInMillis",
                ],
            )?;
        } else {
            only(function, "Api event", p, &["Path", "Method", "RestApiId"])?;
        }
        let index = match p.get(id_key) {
            Some(reference) => {
                let name = reference["Ref"].as_str().ok_or_else(|| {
                    bad(
                        function,
                        format_args!("'{id_key}' must be a !Ref to an API in this template."),
                    )
                })?;
                self.apis
                    .iter()
                    .position(|a| a.id == name && a.http == http)
                    .ok_or_else(|| {
                        bad(
                            function,
                            format_args!("'{id_key}' {name} is not an API in this template."),
                        )
                    })?
            }
            None => {
                let implicit = if http { IMPLICIT_HTTP } else { IMPLICIT_REST };
                match self.apis.iter().position(|a| a.id == implicit) {
                    Some(i) => i,
                    None => {
                        let properties = if http {
                            self.globals.1.clone()
                        } else {
                            self.globals.0.clone()
                        };
                        self.apis.push(Api {
                            id: implicit.to_string(),
                            http,
                            properties,
                            condition: None,
                            paths: Map::new(),
                        });
                        self.apis.len() - 1
                    }
                }
            }
        };

        let (path, method) = match (p.get("Path"), p.get("Method")) {
            (Some(path), Some(method)) => (
                text(function, "Path", path)?.to_string(),
                text(function, "Method", method)?.to_ascii_lowercase(),
            ),
            (None, None) if http => ("$default".to_string(), "any".to_string()),
            _ => return Err(bad(function, "Event is missing 'Path' or 'Method'.")),
        };
        if path != "$default" && !path.starts_with('/') {
            return Err(bad(function, "'Path' must start with '/'."));
        }
        let key = match method.as_str() {
            "any" | "*" => "x-amazon-apigateway-any-method".to_string(),
            m => m.to_string(),
        };
        let uri = json!({"Fn::Sub": [
            "arn:${AWS::Partition}:apigateway:${AWS::Region}:lambda:path/2015-03-31/functions/${Target}/invocations",
            {"Target": arn},
        ]});
        let mut integration = json!({"type": "aws_proxy", "httpMethod": "POST", "uri": uri});
        if http {
            integration["payloadFormatVersion"] = p
                .get("PayloadFormatVersion")
                .cloned()
                .unwrap_or(json!("2.0"));
            if let Some(t) = p.get("TimeoutInMillis") {
                integration["timeoutInMillis"] = t.clone();
            }
        }
        let api = &mut self.apis[index];
        let operation = json!({"x-amazon-apigateway-integration": integration, "responses": {}});
        let item = api.paths.entry(path.clone()).or_insert_with(|| json!({}));
        if item
            .as_object_mut()
            .is_some_and(|o| o.insert(key, operation).is_some())
        {
            return Err(bad(
                function,
                format_args!("API method \"{method}\" defined multiple times for path \"{path}\"."),
            ));
        }

        let method = match method.as_str() {
            "any" | "*" => "*".to_string(),
            m => m.to_ascii_uppercase(),
        };
        // Path parameters match any value.
        let resource: String = path
            .split('/')
            .map(|s| if s.starts_with('{') { "*" } else { s })
            .collect::<Vec<_>>()
            .join("/");
        let resource = if path == "$default" {
            "/$default".to_string()
        } else {
            resource
        };
        let tail = if path == "$default" {
            "*/$default".to_string()
        } else {
            format!("*/{method}{resource}")
        };
        let source = json!({"Fn::Sub": [
            format!("arn:${{AWS::Partition}}:execute-api:${{AWS::Region}}:${{AWS::AccountId}}:${{ApiId}}/{tail}"),
            {"ApiId": reference(&api.id)},
        ]});
        let suffix = if http {
            String::new()
        } else {
            api.stage_suffix()
        };
        Ok(Permission {
            id: format!("{function}{event}Permission{suffix}"),
            source,
        })
    }

    pub fn emit(self, out: &mut Out) -> Result<(), StackError> {
        for api in self.apis {
            let source = Source {
                properties: Map::new(),
                rest: api
                    .condition
                    .iter()
                    .map(|c| ("Condition".to_string(), c.clone()))
                    .collect(),
            };
            if api.http {
                http_api(out, &source, api)?;
            } else {
                rest_api(out, &source, api)?;
            }
        }
        Ok(())
    }
}

/// The given definition with the event routes added, or one made of the routes alone.
fn definition(api: &Api, mut skeleton: Value) -> Result<Value, StackError> {
    let mut body = match api.properties.get("DefinitionBody") {
        Some(Value::Object(o)) => Value::Object(o.clone()),
        Some(_) => return Err(bad(&api.id, "'DefinitionBody' must be an object.")),
        None => {
            skeleton["paths"] = json!({});
            skeleton
        }
    };
    if !body["paths"].is_object() {
        body["paths"] = json!({});
    }
    for (path, item) in &api.paths {
        for (method, operation) in item.as_object().into_iter().flatten() {
            body["paths"][path][method] = operation.clone();
        }
    }
    Ok(body)
}

/// The origin, methods, headers and max age of a `Cors` property, as quoted header values.
fn cors_values(id: &str, cors: &Value) -> Result<[Option<Value>; 4], StackError> {
    match cors.as_object().filter(|o| o.contains_key("AllowOrigin")) {
        Some(o) => {
            only(
                id,
                "Cors",
                o,
                &[
                    "AllowOrigin",
                    "AllowMethods",
                    "AllowHeaders",
                    "MaxAge",
                    "AllowCredentials",
                ],
            )?;
            Ok(
                ["AllowOrigin", "AllowMethods", "AllowHeaders", "MaxAge"]
                    .map(|k| o.get(k).cloned()),
            )
        }
        // A string or an intrinsic is the origin.
        None => Ok([Some(cors.clone()), None, None, None]),
    }
}

fn add_cors(api: &Api, body: &mut Value, cors: &Value) -> Result<(), StackError> {
    let [origin, methods, headers, max_age] = cors_values(&api.id, cors)?;
    let credentials = cors
        .get("AllowCredentials")
        .is_some_and(crate::types::boolean);
    if credentials && origin.as_ref().is_some_and(|o| o == "'*'") {
        return Err(bad(
            &api.id,
            "'AllowCredentials' cannot be used with a '*' origin.",
        ));
    }
    let Some(paths) = body["paths"].as_object_mut() else {
        return Ok(());
    };
    for item in paths.values_mut() {
        let Some(item) = item.as_object_mut() else {
            continue;
        };
        if item.contains_key("options") {
            continue;
        }
        let listed: Vec<String> = item
            .keys()
            .flat_map(|m| match m.as_str() {
                "x-amazon-apigateway-any-method" => {
                    ["DELETE", "GET", "HEAD", "PATCH", "POST", "PUT"]
                        .map(String::from)
                        .to_vec()
                }
                m => vec![m.to_ascii_uppercase()],
            })
            .chain(["OPTIONS".to_string()])
            .collect();
        let mut listed = listed;
        listed.sort();
        listed.dedup();
        let mut parameters = Map::new();
        let mut set = |header: &str, v: Value| {
            parameters.insert(format!("method.response.header.{header}"), v);
        };
        if let Some(o) = &origin {
            set("Access-Control-Allow-Origin", o.clone());
        }
        set(
            "Access-Control-Allow-Methods",
            methods
                .clone()
                .unwrap_or_else(|| json!(format!("'{}'", listed.join(",")))),
        );
        if let Some(h) = &headers {
            set("Access-Control-Allow-Headers", h.clone());
        }
        if let Some(m) = &max_age {
            set("Access-Control-Max-Age", m.clone());
        }
        if credentials {
            set("Access-Control-Allow-Credentials", json!("'true'"));
        }
        item.insert(
            "options".into(),
            json!({"x-amazon-apigateway-integration": {
                "type": "mock",
                "requestTemplates": {"application/json": "{\n  \"statusCode\" : 200\n}\n"},
                "responses": {"default": {"statusCode": "200", "responseParameters": parameters}},
            }}),
        );
    }
    Ok(())
}

fn rest_api(out: &mut Out, source: &Source, api: Api) -> Result<(), StackError> {
    let id = api.id.as_str();
    let mut body = definition(
        &api,
        json!({"swagger": "2.0", "info": {"version": "1.0", "title": reference("AWS::StackName")}}),
    )?;
    if let Some(cors) = api.properties.get("Cors") {
        add_cors(&api, &mut body, cors)?;
    }
    let digest = digest(&body);
    let mut rest = json!({ "Body": body });
    for k in ["Name", "Description", "BinaryMediaTypes", "Tags"] {
        if let Some(v) = api.properties.get(k) {
            rest[k] = match k {
                "Tags" => tag_list(id, v)?,
                _ => v.clone(),
            };
        }
    }
    if let Some(v) = api.properties.get("EndpointConfiguration") {
        let kind = v
            .as_str()
            .map(str::to_string)
            .or_else(|| v["Type"].as_str().map(str::to_string));
        let kind = kind.ok_or_else(|| bad(id, "Invalid EndpointConfiguration."))?;
        rest["EndpointConfiguration"] = json!({"Types": [kind]});
    }
    out.add(source, id, "AWS::ApiGateway::RestApi", rest)?;
    let deployment = format!("{id}Deployment{digest}");
    out.add(
        source,
        &deployment,
        "AWS::ApiGateway::Deployment",
        json!({
            "RestApiId": reference(id),
            "Description": format!("RestApi deployment id: {digest}"),
            // SAM's Swagger definitions also get this stage.
            "StageName": "Stage",
        }),
    )?;
    let mut stage = json!({
        "RestApiId": reference(id),
        "DeploymentId": reference(&deployment),
        "StageName": api.stage(),
    });
    if let Some(v) = api.properties.get("Variables") {
        stage["Variables"] = v.clone();
    }
    let stage_id = format!("{id}{}Stage", api.stage_suffix());
    out.add(source, &stage_id, "AWS::ApiGateway::Stage", stage)?;
    out.aliases.insert(format!("{id}.Stage"), stage_id);
    out.aliases.insert(format!("{id}.Deployment"), deployment);
    Ok(())
}

fn http_api(out: &mut Out, source: &Source, api: Api) -> Result<(), StackError> {
    let id = api.id.as_str();
    let body = definition(
        &api,
        json!({"openapi": "3.0.1", "info": {"version": "1.0", "title": reference("AWS::StackName")}}),
    )?;
    let mut http = json!({ "Body": body });
    for k in ["Name", "Description"] {
        if let Some(v) = api.properties.get(k) {
            http[k] = v.clone();
        }
    }
    let mut tags = Map::new();
    tags.insert("httpapi:createdBy".into(), json!("SAM"));
    if let Some(t) = api.properties.get("Tags") {
        tags.extend(object(id, "Tags", t)?.clone());
    }
    http["Tags"] = Value::Object(tags);
    match api.properties.get("CorsConfiguration") {
        None | Some(Value::Bool(false)) => {}
        Some(Value::Bool(true)) => http["CorsConfiguration"] = json!({"AllowOrigins": ["*"]}),
        Some(v) => http["CorsConfiguration"] = v.clone(),
    }
    out.add(source, id, "AWS::ApiGatewayV2::Api", http)?;
    let stage = api.stage();
    let stage_id = if stage == "$default" {
        format!("{id}ApiGatewayDefaultStage")
    } else {
        format!("{id}{}Stage", api.stage_suffix())
    };
    let mut properties = json!({"ApiId": reference(id), "StageName": stage, "AutoDeploy": true});
    if let Some(v) = api.properties.get("StageVariables") {
        properties["StageVariables"] = v.clone();
    }
    out.add(source, &stage_id, "AWS::ApiGatewayV2::Stage", properties)?;
    out.aliases.insert(format!("{id}.Stage"), stage_id);
    Ok(())
}
