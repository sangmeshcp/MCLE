//! API Gateway REST and HTTP APIs defined by an OpenAPI `Body`, their deployments and stages.
//! The definition is applied through the services' resource, method and route operations.

use super::*;
use std::collections::BTreeMap;

fn rest(e: CloudError) -> StackError {
    failed("ApiGateway", e)
}

fn http(e: CloudError) -> StackError {
    failed("ApiGatewayV2", e)
}

const METHODS: &[&str] = &["get", "put", "post", "delete", "options", "head", "patch"];
const ANY: &str = "x-amazon-apigateway-any-method";
const INTEGRATION: &str = "x-amazon-apigateway-integration";

fn refuse(what: impl std::fmt::Display) -> StackError {
    StackError::new(format!("MCLE does not support {what} in an API definition"))
}

fn known(o: &Value, what: &str, keys: &[&str]) -> Result<(), StackError> {
    match o
        .as_object()
        .into_iter()
        .flatten()
        .find(|(k, _)| !keys.contains(&k.as_str()))
    {
        Some((k, _)) => Err(refuse(format_args!("{what} '{k}'"))),
        None => Ok(()),
    }
}

/// Every `(path, method, operation)` of a definition.
fn operations(body: &Value) -> Result<Vec<(&str, String, &Value)>, StackError> {
    known(
        body,
        "the section",
        &["swagger", "openapi", "info", "paths", "tags"],
    )?;
    let mut out = Vec::new();
    for (path, item) in body["paths"].as_object().into_iter().flatten() {
        for (key, operation) in item.as_object().into_iter().flatten() {
            let method = match key.as_str() {
                ANY => "ANY".to_string(),
                m if METHODS.contains(&m) => m.to_ascii_uppercase(),
                other => return Err(refuse(format_args!("the path item '{other}'"))),
            };
            known(
                operation,
                "the operation member",
                &[
                    INTEGRATION,
                    "responses",
                    "summary",
                    "description",
                    "operationId",
                    "tags",
                    "isDefaultRoute",
                ],
            )?;
            if !operation[INTEGRATION].is_object() {
                return Err(refuse(format_args!(
                    "{method} {path} without an integration"
                )));
            }
            out.push((path.as_str(), method, operation));
        }
    }
    Ok(out)
}

pub static REST_API: TypeDef = TypeDef {
    name: "AWS::ApiGateway::RestApi",
    props: &[
        p("Name", Kind::Str),
        p("Description", Kind::Str),
        p("Body", Kind::Json),
        p("BinaryMediaTypes", Kind::List(&Kind::Str)),
        p(
            "EndpointConfiguration",
            Kind::Struct(&[p("Types", Kind::List(&Kind::Str))]),
        ),
        p("Tags", TAGS),
    ],
    attributes: &["RestApiId", "RootResourceId"],
    handler: &RestApi,
};

struct RestApi;

fn integration_body(i: &Value) -> Result<Value, StackError> {
    known(
        i,
        "the integration member",
        &[
            "type",
            "uri",
            "httpMethod",
            "requestTemplates",
            "requestParameters",
            "passthroughBehavior",
            "contentHandling",
            "timeoutInMillis",
            "credentials",
            "responses",
            "payloadFormatVersion",
        ],
    )?;
    let mut out = json!({"type": text(&i["type"]).to_ascii_uppercase()});
    for k in [
        "uri",
        "requestTemplates",
        "requestParameters",
        "contentHandling",
        "credentials",
        "timeoutInMillis",
    ] {
        if !i[k].is_null() {
            out[k] = i[k].clone();
        }
    }
    if !i["httpMethod"].is_null() {
        // The wire name of `integrationHttpMethod`.
        out["httpMethod"] = i["httpMethod"].clone();
    }
    if !i["passthroughBehavior"].is_null() {
        out["passthroughBehavior"] = json!(text(&i["passthroughBehavior"]).to_ascii_uppercase());
    }
    Ok(out)
}

/// Creates the resources and methods of `body` under the root resource.
async fn apply_rest(api: &Api<'_>, id: &str, root: &str, body: &Value) -> Result<(), StackError> {
    let mut resources = BTreeMap::from([(String::new(), root.to_string())]);
    for (path, method, operation) in operations(body)? {
        let mut at = String::new();
        let mut resource = root.to_string();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            at = format!("{at}/{part}");
            resource = match resources.get(&at) {
                Some(id) => id.clone(),
                None => {
                    let made = api
                        .rest(
                            "apigateway",
                            "CreateResource",
                            &[("restApiId", id), ("parentId", &resource)],
                            json!({ "pathPart": part }),
                        )
                        .await
                        .map_err(rest)?;
                    let made = text(&made["id"]);
                    resources.insert(at.clone(), made.clone());
                    made
                }
            };
        }
        let params = [
            ("restApiId", id),
            ("resourceId", resource.as_str()),
            ("httpMethod", &method),
        ];
        api.rest(
            "apigateway",
            "PutMethod",
            &params,
            json!({"authorizationType": "NONE"}),
        )
        .await
        .map_err(rest)?;
        let integration = &operation[INTEGRATION];
        api.rest(
            "apigateway",
            "PutIntegration",
            &params,
            integration_body(integration)?,
        )
        .await
        .map_err(rest)?;
        for (pattern, response) in integration["responses"].as_object().into_iter().flatten() {
            known(
                response,
                "the integration response member",
                &["statusCode", "responseParameters", "responseTemplates"],
            )?;
            let status = text(&response["statusCode"]);
            let params = [
                params[0],
                params[1],
                params[2],
                ("statusCode", status.as_str()),
            ];
            let headers: Map<String, Value> = response["responseParameters"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| (k.clone(), json!(false)))
                .collect();
            api.rest(
                "apigateway",
                "PutMethodResponse",
                &params,
                json!({ "responseParameters": headers }),
            )
            .await
            .map_err(rest)?;
            let mut body = json!({});
            for k in ["responseParameters", "responseTemplates"] {
                if !response[k].is_null() {
                    body[k] = response[k].clone();
                }
            }
            if pattern != "default" {
                body["selectionPattern"] = json!(pattern);
            }
            api.rest("apigateway", "PutIntegrationResponse", &params, body)
                .await
                .map_err(rest)?;
        }
    }
    Ok(())
}

async fn clear_rest(api: &Api<'_>, id: &str, root: &str) -> Result<(), StackError> {
    let all = api
        .raw(
            "apigateway",
            "GetResources",
            vec![("restApiId".into(), id.into())],
            vec![
                ("limit".into(), "500".into()),
                ("embed".into(), "methods".into()),
            ],
            Vec::new(),
            Value::Null,
            Vec::new(),
        )
        .await
        .map_err(rest)?;
    let all = parsed("GetResources", all.body);
    let items = if all["item"].is_array() {
        &all["item"]
    } else {
        &all["items"]
    };
    for r in list(items) {
        let resource = text(&r["id"]);
        if resource == root {
            for (method, _) in r["resourceMethods"].as_object().into_iter().flatten() {
                let params = [
                    ("restApiId", id),
                    ("resourceId", root),
                    ("httpMethod", method.as_str()),
                ];
                gone(
                    "ApiGateway",
                    api.rest("apigateway", "DeleteMethod", &params, Value::Null)
                        .await,
                )?;
            }
        } else if r["parentId"] == root {
            let params = [("restApiId", id), ("resourceId", resource.as_str())];
            gone(
                "ApiGateway",
                api.rest("apigateway", "DeleteResource", &params, Value::Null)
                    .await,
            )?;
        }
    }
    Ok(())
}

fn api_name(api: &Api<'_>, props: &Value) -> String {
    match (&props["Name"], &props["Body"]["info"]["title"]) {
        (Value::Null, Value::Null) => api.name(100),
        (Value::Null, title) => text(title),
        (name, _) => text(name),
    }
}

fn patch(op: &str, path: String, value: String) -> Value {
    json!({"op": op, "path": path, "value": value})
}

#[async_trait::async_trait]
impl Handler for RestApi {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        operations(&props["Body"])?;
        let mut body = json!({"name": api_name(api, props)});
        for (from, to) in [
            ("Description", "description"),
            ("BinaryMediaTypes", "binaryMediaTypes"),
        ] {
            if !props[from].is_null() {
                body[to] = props[from].clone();
            }
        }
        if let Some(types) = props["EndpointConfiguration"].get("Types") {
            body["endpointConfiguration"] = json!({ "types": types });
        }
        let tags: Map<String, Value> = tags(api, &props["Tags"])
            .into_iter()
            .map(|(k, v)| (k, json!(v)))
            .collect();
        if !tags.is_empty() {
            body["tags"] = Value::Object(tags);
        }
        let out = api
            .call("apigateway", "CreateRestApi", body)
            .await
            .map_err(rest)?;
        let (id, root) = (text(&out["id"]), text(&out["rootResourceId"]));
        let made = Physical {
            id: id.clone(),
            attributes: json!({"RestApiId": id, "RootResourceId": root}),
            data: Value::Null,
        };
        apply_rest(api, &id, &root, &props["Body"])
            .await
            .map_err(|e| e.with_physical(made.clone()))?;
        Ok(made)
    }

    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        for k in ["BinaryMediaTypes", "EndpointConfiguration", "Tags"] {
            if old[k] != new[k] {
                return Err(StackError::new(format!(
                    "MCLE stacks do not change {k} of a REST API"
                )));
            }
        }
        let mut operations_ = Vec::new();
        if api_name(api, old) != api_name(api, new) {
            operations_.push(patch("replace", "/name".into(), api_name(api, new)));
        }
        if old["Description"] != new["Description"] {
            operations_.push(patch(
                "replace",
                "/description".into(),
                text(&new["Description"]),
            ));
        }
        if !operations_.is_empty() {
            api.rest(
                "apigateway",
                "UpdateRestApi",
                &[("restApiId", &current.id)],
                json!({ "patchOperations": operations_ }),
            )
            .await
            .map_err(rest)?;
        }
        if old["Body"] != new["Body"] {
            operations(&new["Body"])?;
            let root = text(&current.attributes["RootResourceId"]);
            clear_rest(api, &current.id, &root).await?;
            apply_rest(api, &current.id, &root, &new["Body"]).await?;
        }
        Ok(current.clone())
    }

    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "ApiGateway",
            api.rest(
                "apigateway",
                "DeleteRestApi",
                &[("restApiId", &current.id)],
                Value::Null,
            )
            .await,
        )
    }
}

pub static DEPLOYMENT: TypeDef = TypeDef {
    name: "AWS::ApiGateway::Deployment",
    props: &[
        p("RestApiId", Kind::Str).req().fixed(),
        p("StageName", Kind::Str).fixed(),
        p("Description", Kind::Str).fixed(),
    ],
    attributes: &["DeploymentId"],
    handler: &Deployment,
};

struct Deployment;

#[async_trait::async_trait]
impl Handler for Deployment {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let mut body = json!({});
        for (from, to) in [("StageName", "stageName"), ("Description", "description")] {
            if !props[from].is_null() {
                body[to] = props[from].clone();
            }
        }
        let out = api
            .rest(
                "apigateway",
                "CreateDeployment",
                &[("restApiId", &text(&props["RestApiId"]))],
                body,
            )
            .await
            .map_err(rest)?;
        let id = text(&out["id"]);
        Ok(Physical {
            attributes: json!({ "DeploymentId": id }),
            id,
            data: Value::Null,
        })
    }
    async fn update(
        &self,
        _: &Api<'_>,
        current: &Physical,
        _: &Value,
        _: &Value,
    ) -> Result<Physical, StackError> {
        Ok(current.clone())
    }
    async fn delete(
        &self,
        api: &Api<'_>,
        current: &Physical,
        props: &Value,
    ) -> Result<(), StackError> {
        let api_id = text(&props["RestApiId"]);
        let stage = text(&props["StageName"]);
        if !stage.is_empty() {
            let params = [
                ("restApiId", api_id.as_str()),
                ("stageName", stage.as_str()),
            ];
            // A later deployment may have taken the stage over.
            let found = exists(
                "ApiGateway",
                api.rest("apigateway", "GetStage", &params, Value::Null)
                    .await,
            )?;
            if found.is_some_and(|s| s["deploymentId"] == current.id.as_str()) {
                gone(
                    "ApiGateway",
                    api.rest("apigateway", "DeleteStage", &params, Value::Null)
                        .await,
                )?;
            }
        }
        let params = [
            ("restApiId", api_id.as_str()),
            ("deploymentId", current.id.as_str()),
        ];
        gone(
            "ApiGateway",
            api.rest("apigateway", "DeleteDeployment", &params, Value::Null)
                .await,
        )
    }
}

pub static STAGE: TypeDef = TypeDef {
    name: "AWS::ApiGateway::Stage",
    props: &[
        p("RestApiId", Kind::Str).req().fixed(),
        p("StageName", Kind::Str).req().fixed(),
        p("DeploymentId", Kind::Str).req(),
        p("Description", Kind::Str),
        p("Variables", Kind::Json),
    ],
    attributes: &[],
    handler: &Stage,
};

struct Stage;

#[async_trait::async_trait]
impl Handler for Stage {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = text(&props["StageName"]);
        let mut body = json!({"stageName": name, "deploymentId": props["DeploymentId"]});
        if !props["Description"].is_null() {
            body["description"] = props["Description"].clone();
        }
        if let Some(v) = props["Variables"].as_object() {
            let v: Map<String, Value> =
                v.iter().map(|(k, v)| (k.clone(), json!(text(v)))).collect();
            body["variables"] = Value::Object(v);
        }
        api.rest(
            "apigateway",
            "CreateStage",
            &[("restApiId", &text(&props["RestApiId"]))],
            body,
        )
        .await
        .map_err(rest)?;
        Ok(Physical {
            id: name,
            ..Default::default()
        })
    }
    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        let mut changes = vec![patch(
            "replace",
            "/deploymentId".into(),
            text(&new["DeploymentId"]),
        )];
        if old["Description"] != new["Description"] {
            changes.push(patch(
                "replace",
                "/description".into(),
                text(&new["Description"]),
            ));
        }
        for (k, v) in new["Variables"].as_object().into_iter().flatten() {
            changes.push(patch("replace", format!("/variables/{k}"), text(v)));
        }
        for (k, _) in old["Variables"].as_object().into_iter().flatten() {
            if new["Variables"].get(k).is_none() {
                changes.push(json!({"op": "remove", "path": format!("/variables/{k}")}));
            }
        }
        let api_id = text(&new["RestApiId"]);
        let params = [
            ("restApiId", api_id.as_str()),
            ("stageName", current.id.as_str()),
        ];
        api.rest(
            "apigateway",
            "UpdateStage",
            &params,
            json!({ "patchOperations": changes }),
        )
        .await
        .map_err(rest)?;
        Ok(current.clone())
    }
    async fn delete(
        &self,
        api: &Api<'_>,
        current: &Physical,
        props: &Value,
    ) -> Result<(), StackError> {
        let api_id = text(&props["RestApiId"]);
        let params = [
            ("restApiId", api_id.as_str()),
            ("stageName", current.id.as_str()),
        ];
        gone(
            "ApiGateway",
            api.rest("apigateway", "DeleteStage", &params, Value::Null)
                .await,
        )
    }
}

const CORS: &[Prop] = &[
    p("AllowOrigins", Kind::List(&Kind::Str)),
    p("AllowMethods", Kind::List(&Kind::Str)),
    p("AllowHeaders", Kind::List(&Kind::Str)),
    p("ExposeHeaders", Kind::List(&Kind::Str)),
    p("MaxAge", Kind::Num),
    p("AllowCredentials", Kind::Bool),
];

pub static HTTP_API: TypeDef = TypeDef {
    name: "AWS::ApiGatewayV2::Api",
    props: &[
        p("Name", Kind::Str),
        p("ProtocolType", Kind::Enum(&["HTTP"])).fixed(),
        p("Description", Kind::Str),
        p("Body", Kind::Json),
        p("CorsConfiguration", Kind::Struct(CORS)),
        p("Tags", Kind::Json),
    ],
    attributes: &["ApiId", "ApiEndpoint"],
    handler: &HttpApi,
};

struct HttpApi;

fn cors(v: &Value) -> Value {
    v.as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| {
            let key = format!("{}{}", k[..1].to_ascii_lowercase(), &k[1..]);
            let v = match k.as_str() {
                "MaxAge" => number(v),
                "AllowCredentials" => json!(boolean(v)),
                _ => v.clone(),
            };
            (key, v)
        })
        .collect::<Map<_, _>>()
        .into()
}

async fn apply_http(api: &Api<'_>, id: &str, body: &Value) -> Result<(), StackError> {
    for (path, method, operation) in operations(body)? {
        let i = &operation[INTEGRATION];
        known(
            i,
            "the integration member",
            &[
                "type",
                "uri",
                "httpMethod",
                "payloadFormatVersion",
                "timeoutInMillis",
                "connectionType",
            ],
        )?;
        if !text(&i["type"]).eq_ignore_ascii_case("aws_proxy") {
            return Err(refuse(format_args!(
                "the integration type {}",
                text(&i["type"])
            )));
        }
        let mut body = json!({
            "integrationType": "AWS_PROXY",
            "integrationUri": i["uri"],
            "integrationMethod": "POST",
            "payloadFormatVersion": match &i["payloadFormatVersion"] {
                Value::Null => json!("2.0"),
                v => json!(text(v)),
            },
        });
        if !i["timeoutInMillis"].is_null() {
            body["timeoutInMillis"] = number(&i["timeoutInMillis"]);
        }
        let made = api
            .rest("apigatewayv2", "CreateIntegration", &[("ApiId", id)], body)
            .await
            .map_err(http)?;
        let key = if path == "$default" {
            path.to_string()
        } else {
            format!("{method} {path}")
        };
        api.rest(
            "apigatewayv2",
            "CreateRoute",
            &[("ApiId", id)],
            json!({"routeKey": key, "target": format!("integrations/{}", text(&made["integrationId"]))}),
        )
        .await
        .map_err(http)?;
    }
    Ok(())
}

async fn clear_http(api: &Api<'_>, id: &str) -> Result<(), StackError> {
    for (list_op, delete_op, label, key) in [
        ("GetRoutes", "DeleteRoute", "RouteId", "routeId"),
        (
            "GetIntegrations",
            "DeleteIntegration",
            "IntegrationId",
            "integrationId",
        ),
    ] {
        let all = api
            .rest("apigatewayv2", list_op, &[("ApiId", id)], Value::Null)
            .await
            .map_err(http)?;
        for item in list(&all["items"]) {
            let child = text(&item[key]);
            let params = [("ApiId", id), (label, child.as_str())];
            gone(
                "ApiGatewayV2",
                api.rest("apigatewayv2", delete_op, &params, Value::Null)
                    .await,
            )?;
        }
    }
    Ok(())
}

fn http_body(api: &Api<'_>, props: &Value) -> Value {
    let mut body = json!({"name": api_name(api, props)});
    if !props["Description"].is_null() {
        body["description"] = props["Description"].clone();
    }
    if !props["CorsConfiguration"].is_null() {
        body["corsConfiguration"] = cors(&props["CorsConfiguration"]);
    }
    body
}

#[async_trait::async_trait]
impl Handler for HttpApi {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        operations(&props["Body"])?;
        let mut body = http_body(api, props);
        body["protocolType"] = json!("HTTP");
        let mut all: Map<String, Value> = tags(api, &Value::Null)
            .into_iter()
            .map(|(k, v)| (k, json!(v)))
            .collect();
        for (k, v) in props["Tags"].as_object().into_iter().flatten() {
            all.insert(k.clone(), json!(text(v)));
        }
        if !all.is_empty() {
            body["tags"] = Value::Object(all);
        }
        let out = api
            .call("apigatewayv2", "CreateApi", body)
            .await
            .map_err(http)?;
        let id = text(&out["apiId"]);
        let made = Physical {
            id: id.clone(),
            attributes: json!({"ApiId": id, "ApiEndpoint": out["apiEndpoint"]}),
            data: Value::Null,
        };
        apply_http(api, &id, &props["Body"])
            .await
            .map_err(|e| e.with_physical(made.clone()))?;
        Ok(made)
    }

    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        if old["Tags"] != new["Tags"] {
            return Err(StackError::new(
                "MCLE stacks do not change the tags of an HTTP API",
            ));
        }
        let id = current.id.as_str();
        if http_body(api, old) != http_body(api, new) {
            api.rest(
                "apigatewayv2",
                "UpdateApi",
                &[("ApiId", id)],
                http_body(api, new),
            )
            .await
            .map_err(http)?;
            if !old["CorsConfiguration"].is_null() && new["CorsConfiguration"].is_null() {
                api.rest(
                    "apigatewayv2",
                    "DeleteCorsConfiguration",
                    &[("ApiId", id)],
                    Value::Null,
                )
                .await
                .map_err(http)?;
            }
        }
        if old["Body"] != new["Body"] {
            operations(&new["Body"])?;
            clear_http(api, id).await?;
            apply_http(api, id, &new["Body"]).await?;
        }
        Ok(current.clone())
    }

    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "ApiGatewayV2",
            api.rest(
                "apigatewayv2",
                "DeleteApi",
                &[("ApiId", &current.id)],
                Value::Null,
            )
            .await,
        )
    }
}

pub static HTTP_STAGE: TypeDef = TypeDef {
    name: "AWS::ApiGatewayV2::Stage",
    props: &[
        p("ApiId", Kind::Str).req().fixed(),
        p("StageName", Kind::Str).req().fixed(),
        p("AutoDeploy", Kind::Bool),
        p("Description", Kind::Str),
        p("StageVariables", Kind::Json),
    ],
    attributes: &[],
    handler: &HttpStage,
};

struct HttpStage;

fn stage_body(props: &Value) -> Value {
    let mut body = json!({"autoDeploy": boolean(&props["AutoDeploy"])});
    if !props["Description"].is_null() {
        body["description"] = props["Description"].clone();
    }
    let variables: Map<String, Value> = props["StageVariables"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), json!(text(v))))
        .collect();
    body["stageVariables"] = Value::Object(variables);
    body
}

#[async_trait::async_trait]
impl Handler for HttpStage {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = text(&props["StageName"]);
        let mut body = stage_body(props);
        body["stageName"] = json!(name);
        api.rest(
            "apigatewayv2",
            "CreateStage",
            &[("ApiId", &text(&props["ApiId"]))],
            body,
        )
        .await
        .map_err(http)?;
        Ok(Physical {
            id: name,
            ..Default::default()
        })
    }
    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        _: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        let api_id = text(&new["ApiId"]);
        let params = [
            ("ApiId", api_id.as_str()),
            ("StageName", current.id.as_str()),
        ];
        api.rest("apigatewayv2", "UpdateStage", &params, stage_body(new))
            .await
            .map_err(http)?;
        Ok(current.clone())
    }
    async fn delete(
        &self,
        api: &Api<'_>,
        current: &Physical,
        props: &Value,
    ) -> Result<(), StackError> {
        let api_id = text(&props["ApiId"]);
        let params = [
            ("ApiId", api_id.as_str()),
            ("StageName", current.id.as_str()),
        ];
        gone(
            "ApiGatewayV2",
            api.rest("apigatewayv2", "DeleteStage", &params, Value::Null)
                .await,
        )
    }
}
