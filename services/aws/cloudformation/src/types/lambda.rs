use super::*;
use base64::Engine;

const CODE: &[Prop] = &[
    p("ZipFile", Kind::Str),
    p("S3Bucket", Kind::Str),
    p("S3Key", Kind::Str),
    p("S3ObjectVersion", Kind::Str),
    p("ImageUri", Kind::Str),
];
const LAYER_CONTENT: &[Prop] = &[
    p("S3Bucket", Kind::Str).req(),
    p("S3Key", Kind::Str).req(),
    p("S3ObjectVersion", Kind::Str),
];
const ENVIRONMENT: &[Prop] = &[p("Variables", Kind::Json)];
const DEAD_LETTER: &[Prop] = &[p("TargetArn", Kind::Str)];
const TRACING: &[Prop] = &[p("Mode", Kind::Enum(&["Active", "PassThrough"]))];
const STORAGE: &[Prop] = &[p("Size", Kind::Num).req()];
/// Configuration the function's own operations take under the same name.
const CONFIGURATION: &[&str] = &[
    "Role",
    "Runtime",
    "Handler",
    "Description",
    "Timeout",
    "MemorySize",
    "Environment",
    "Layers",
    "DeadLetterConfig",
    "TracingConfig",
    "EphemeralStorage",
];

fn fail(e: CloudError) -> StackError {
    failed("Lambda", e)
}

fn configuration(props: &Value, only: impl Fn(&str) -> bool) -> Map<String, Value> {
    let mut out = Map::new();
    for k in CONFIGURATION {
        if only(k) && !props[*k].is_null() {
            let v = match *k {
                "Timeout" | "MemorySize" => number(&props[*k]),
                "EphemeralStorage" => json!({"Size": number(&props[*k]["Size"])}),
                "Environment" => {
                    let variables: Map<String, Value> = props[*k]["Variables"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(k, v)| (k.clone(), json!(text(v))))
                        .collect();
                    json!({ "Variables": variables })
                }
                _ => props[*k].clone(),
            };
            out.insert((*k).into(), v);
        }
    }
    out
}

/// The `Code` argument; inline source becomes the archive CloudFormation would upload.
fn code(props: &Value) -> Result<Map<String, Value>, StackError> {
    let code = &props["Code"];
    let mut out = code.as_object().cloned().unwrap_or_default();
    if let Some(source) = code["ZipFile"].as_str() {
        let runtime = text(&props["Runtime"]);
        let file = if runtime.starts_with("python") {
            "index.py"
        } else if runtime.starts_with("nodejs") {
            if source.contains("import ") && source.contains(" from ") {
                "index.mjs"
            } else {
                "index.js"
            }
        } else {
            return Err(StackError::new(
                "ZipFile can only be used with Python and Node.js runtimes",
            ));
        };
        let zip = mcle_runtime::zip::stored(&[(file, source.as_bytes())]);
        out.insert(
            "ZipFile".into(),
            json!(base64::engine::general_purpose::STANDARD.encode(zip)),
        );
    }
    Ok(out)
}

pub static FUNCTION: TypeDef = TypeDef {
    name: "AWS::Lambda::Function",
    props: &[
        p("FunctionName", Kind::Str).fixed(),
        p("PackageType", Kind::Enum(&["Zip", "Image"])).fixed(),
        p("Code", Kind::Struct(CODE)).req(),
        p("Role", Kind::Str).req(),
        p("Runtime", Kind::Str),
        p("Handler", Kind::Str),
        p("Description", Kind::Str),
        p("Timeout", Kind::Num),
        p("MemorySize", Kind::Num),
        p("Environment", Kind::Struct(ENVIRONMENT)),
        p("Architectures", Kind::List(&Kind::Str)),
        p("Layers", Kind::List(&Kind::Str)),
        p("DeadLetterConfig", Kind::Struct(DEAD_LETTER)),
        p("TracingConfig", Kind::Struct(TRACING)),
        p("EphemeralStorage", Kind::Struct(STORAGE)),
        p("ReservedConcurrentExecutions", Kind::Num),
        p("Tags", TAGS),
    ],
    attributes: &["Arn"],
    handler: &Function,
};

struct Function;

async fn concurrency(api: &Api<'_>, name: &str, props: &Value) -> Result<(), StackError> {
    let params = [("FunctionName", name)];
    let v = &props["ReservedConcurrentExecutions"];
    if v.is_null() {
        gone(
            "Lambda",
            api.rest("lambda", "DeleteFunctionConcurrency", &params, Value::Null)
                .await,
        )
    } else {
        api.rest(
            "lambda",
            "PutFunctionConcurrency",
            &params,
            json!({"ReservedConcurrentExecutions": number(v)}),
        )
        .await
        .map(drop)
        .map_err(fail)
    }
}

#[async_trait::async_trait]
impl Handler for Function {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = match &props["FunctionName"] {
            Value::Null => api.name(64),
            v => text(v),
        };
        let found = exists(
            "Lambda",
            api.rest(
                "lambda",
                "GetFunction",
                &[("FunctionName", &name)],
                Value::Null,
            )
            .await,
        )?;
        claim(api, found.is_some(), "AWS::Lambda::Function", &name)?;
        let arn = match found {
            Some(out) => out["Configuration"]["FunctionArn"].clone(),
            None => {
                let mut body = configuration(props, |_| true);
                body.insert("FunctionName".into(), json!(name));
                body.insert("Code".into(), Value::Object(code(props)?));
                for k in ["PackageType", "Architectures"] {
                    if !props[k].is_null() {
                        body.insert(k.into(), props[k].clone());
                    }
                }
                let tags: Map<String, Value> = tags(api, &props["Tags"])
                    .into_iter()
                    .map(|(k, v)| (k, json!(v)))
                    .collect();
                if !tags.is_empty() {
                    body.insert("Tags".into(), Value::Object(tags));
                }
                api.call("lambda", "CreateFunction", Value::Object(body))
                    .await
                    .map_err(fail)?["FunctionArn"]
                    .clone()
            }
        };
        let made = Physical {
            id: name.clone(),
            attributes: json!({ "Arn": arn }),
            data: Value::Null,
        };
        if !props["ReservedConcurrentExecutions"].is_null() {
            concurrency(api, &name, props)
                .await
                .map_err(|e| e.with_physical(made.clone()))?;
        }
        Ok(made)
    }

    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        let name = current.id.as_str();
        let params = [("FunctionName", name)];
        let changed = |k: &str| old[k] != new[k];
        let mut body = configuration(new, |k| changed(k));
        // A setting the template dropped goes back to the service's default.
        for (k, default) in [
            ("Description", json!("")),
            ("Timeout", json!(3)),
            ("MemorySize", json!(128)),
            ("Environment", json!({"Variables": {}})),
            ("Layers", json!([])),
            ("DeadLetterConfig", json!({})),
            ("TracingConfig", json!({"Mode": "PassThrough"})),
            ("EphemeralStorage", json!({"Size": 512})),
        ] {
            if changed(k) && new[k].is_null() {
                body.insert(k.into(), default);
            }
        }
        if !body.is_empty() {
            api.rest(
                "lambda",
                "UpdateFunctionConfiguration",
                &params,
                Value::Object(body),
            )
            .await
            .map_err(fail)?;
        }
        if changed("Code") || changed("Architectures") {
            let mut body = code(new)?;
            if !new["Architectures"].is_null() {
                body.insert("Architectures".into(), new["Architectures"].clone());
            }
            api.rest("lambda", "UpdateFunctionCode", &params, Value::Object(body))
                .await
                .map_err(fail)?;
        }
        if changed("ReservedConcurrentExecutions") {
            concurrency(api, name, new).await?;
        }
        let (before, after) = (tags(api, &old["Tags"]), tags(api, &new["Tags"]));
        let arn = current.attributes["Arn"].as_str().unwrap_or_default();
        let dropped: Vec<(String, String)> = before
            .iter()
            .filter(|(k, _)| after.iter().all(|(x, _)| x != k))
            .map(|(k, _)| ("tagKeys".to_string(), k.clone()))
            .collect();
        if !dropped.is_empty() {
            api.raw(
                "lambda",
                "UntagResource",
                vec![("Resource".into(), arn.into())],
                dropped,
                Vec::new(),
                Value::Null,
                Vec::new(),
            )
            .await
            .map_err(fail)?;
        }
        if before != after && !after.is_empty() {
            let tags: Map<String, Value> = after.into_iter().map(|(k, v)| (k, json!(v))).collect();
            api.rest(
                "lambda",
                "TagResource",
                &[("Resource", arn)],
                json!({ "Tags": tags }),
            )
            .await
            .map_err(fail)?;
        }
        Ok(current.clone())
    }

    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "Lambda",
            api.rest(
                "lambda",
                "DeleteFunction",
                &[("FunctionName", &current.id)],
                Value::Null,
            )
            .await,
        )
    }
}

pub static PERMISSION: TypeDef = TypeDef {
    name: "AWS::Lambda::Permission",
    props: &[
        p("FunctionName", Kind::Str).req().fixed(),
        p("Action", Kind::Str).req().fixed(),
        p("Principal", Kind::Str).req().fixed(),
        p("SourceArn", Kind::Str).fixed(),
        p("SourceAccount", Kind::Str).fixed(),
        p("PrincipalOrgID", Kind::Str).fixed(),
        p("EventSourceToken", Kind::Str).fixed(),
        p("FunctionUrlAuthType", Kind::Enum(&["AWS_IAM", "NONE"])).fixed(),
    ],
    attributes: &["Id"],
    handler: &Permission,
};

struct Permission;

#[async_trait::async_trait]
impl Handler for Permission {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let id = api.name(100);
        let mut body = props.as_object().cloned().unwrap_or_default();
        body.remove("FunctionName");
        body.insert("StatementId".into(), json!(id));
        api.rest(
            "lambda",
            "AddPermission",
            &[("FunctionName", &text(&props["FunctionName"]))],
            Value::Object(body),
        )
        .await
        .map_err(fail)?;
        Ok(Physical {
            attributes: json!({ "Id": id }),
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
        gone(
            "Lambda",
            api.rest(
                "lambda",
                "RemovePermission",
                &[
                    ("FunctionName", &text(&props["FunctionName"])),
                    ("StatementId", &current.id),
                ],
                Value::Null,
            )
            .await,
        )
    }
}

pub static LAYER_VERSION: TypeDef = TypeDef {
    name: "AWS::Lambda::LayerVersion",
    props: &[
        p("Content", Kind::Struct(LAYER_CONTENT)).req().fixed(),
        p("LayerName", Kind::Str).fixed(),
        p("Description", Kind::Str).fixed(),
        p("LicenseInfo", Kind::Str).fixed(),
        p("CompatibleRuntimes", Kind::List(&Kind::Str)).fixed(),
        p("CompatibleArchitectures", Kind::List(&Kind::Str)).fixed(),
    ],
    attributes: &["LayerVersionArn"],
    handler: &LayerVersion,
};

struct LayerVersion;

#[async_trait::async_trait]
impl Handler for LayerVersion {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let mut body = props.as_object().cloned().unwrap_or_default();
        let name = body
            .remove("LayerName")
            .map(|n| text(&n))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| api.name(140));
        let out = api
            .rest(
                "lambda",
                "PublishLayerVersion",
                &[("LayerName", &name)],
                Value::Object(body),
            )
            .await
            .map_err(fail)?;
        Ok(Physical {
            id: text(&out["LayerVersionArn"]),
            attributes: json!({"LayerVersionArn": out["LayerVersionArn"]}),
            data: json!({"name": name, "version": out["Version"]}),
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
    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        let params = [
            ("LayerName", text(&current.data["name"])),
            ("VersionNumber", text(&current.data["version"])),
        ];
        let params: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        gone(
            "Lambda",
            api.rest("lambda", "DeleteLayerVersion", &params, Value::Null)
                .await,
        )
    }
}

pub static VERSION: TypeDef = TypeDef {
    name: "AWS::Lambda::Version",
    props: &[
        p("FunctionName", Kind::Str).req().fixed(),
        p("Description", Kind::Str).fixed(),
        p("CodeSha256", Kind::Str).fixed(),
    ],
    attributes: &["Version", "FunctionArn"],
    handler: &Version,
};

struct Version;

#[async_trait::async_trait]
impl Handler for Version {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let mut body = props.as_object().cloned().unwrap_or_default();
        body.remove("FunctionName");
        let out = api
            .rest(
                "lambda",
                "PublishVersion",
                &[("FunctionName", &text(&props["FunctionName"]))],
                Value::Object(body),
            )
            .await
            .map_err(fail)?;
        Ok(Physical {
            id: text(&out["FunctionArn"]),
            attributes: json!({"Version": out["Version"], "FunctionArn": out["FunctionArn"]}),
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
        let version = text(&current.attributes["Version"]);
        let out = api
            .raw(
                "lambda",
                "DeleteFunction",
                vec![("FunctionName".into(), text(&props["FunctionName"]))],
                vec![("Qualifier".into(), version)],
                Vec::new(),
                Value::Null,
                Vec::new(),
            )
            .await;
        gone("Lambda", out.map(|_| Value::Null))
    }
}

pub static ALIAS: TypeDef = TypeDef {
    name: "AWS::Lambda::Alias",
    props: &[
        p("FunctionName", Kind::Str).req().fixed(),
        p("Name", Kind::Str).req().fixed(),
        p("FunctionVersion", Kind::Str).req(),
        p("Description", Kind::Str),
    ],
    attributes: &["AliasArn"],
    handler: &Alias,
};

struct Alias;

fn alias(out: &Value) -> Physical {
    Physical {
        id: text(&out["AliasArn"]),
        attributes: json!({"AliasArn": out["AliasArn"]}),
        data: Value::Null,
    }
}

#[async_trait::async_trait]
impl Handler for Alias {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let function = text(&props["FunctionName"]);
        let mut body = props.as_object().cloned().unwrap_or_default();
        body.remove("FunctionName");
        let out = api
            .rest(
                "lambda",
                "CreateAlias",
                &[("FunctionName", &function)],
                Value::Object(body),
            )
            .await
            .map_err(fail)?;
        Ok(alias(&out))
    }
    async fn update(
        &self,
        api: &Api<'_>,
        _: &Physical,
        _: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        let out = api
            .rest(
                "lambda",
                "UpdateAlias",
                &[
                    ("FunctionName", &text(&new["FunctionName"])),
                    ("Name", &text(&new["Name"])),
                ],
                json!({"FunctionVersion": text(&new["FunctionVersion"]), "Description": text(&new["Description"])}),
            )
            .await
            .map_err(fail)?;
        Ok(alias(&out))
    }
    async fn delete(&self, api: &Api<'_>, _: &Physical, props: &Value) -> Result<(), StackError> {
        gone(
            "Lambda",
            api.rest(
                "lambda",
                "DeleteAlias",
                &[
                    ("FunctionName", &text(&props["FunctionName"])),
                    ("Name", &text(&props["Name"])),
                ],
                Value::Null,
            )
            .await,
        )
    }
}

const FILTER: &[Prop] = &[p("Pattern", Kind::Str)];
const FILTERS: &[Prop] = &[p("Filters", Kind::List(&Kind::Struct(FILTER)))];
const SCALING: &[Prop] = &[p("MaximumConcurrency", Kind::Num)];
const MAPPING: &[&str] = &[
    "BatchSize",
    "Enabled",
    "MaximumBatchingWindowInSeconds",
    "FunctionResponseTypes",
    "FilterCriteria",
    "ScalingConfig",
];

pub static EVENT_SOURCE_MAPPING: TypeDef = TypeDef {
    name: "AWS::Lambda::EventSourceMapping",
    props: &[
        p("FunctionName", Kind::Str).req(),
        p("EventSourceArn", Kind::Str).req().fixed(),
        p("StartingPosition", Kind::Enum(&["LATEST", "TRIM_HORIZON"])).fixed(),
        p("BatchSize", Kind::Num),
        p("Enabled", Kind::Bool),
        p("MaximumBatchingWindowInSeconds", Kind::Num),
        p("FunctionResponseTypes", Kind::List(&Kind::Str)),
        p("FilterCriteria", Kind::Struct(FILTERS)),
        p("ScalingConfig", Kind::Struct(SCALING)),
    ],
    attributes: &["Id", "EventSourceMappingArn"],
    handler: &Mapping,
};

struct Mapping;

fn mapping_value(k: &str, v: &Value) -> Value {
    match k {
        "Enabled" => json!(boolean(v)),
        "BatchSize" | "MaximumBatchingWindowInSeconds" => number(v),
        "ScalingConfig" => json!({"MaximumConcurrency": number(&v["MaximumConcurrency"])}),
        _ => v.clone(),
    }
}

#[async_trait::async_trait]
impl Handler for Mapping {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let mut body = Map::new();
        for k in ["FunctionName", "EventSourceArn", "StartingPosition"]
            .iter()
            .chain(MAPPING)
        {
            if !props[*k].is_null() {
                body.insert((*k).into(), mapping_value(k, &props[*k]));
            }
        }
        let out = api
            .call("lambda", "CreateEventSourceMapping", Value::Object(body))
            .await
            .map_err(fail)?;
        Ok(Physical {
            id: text(&out["UUID"]),
            attributes: json!({"Id": out["UUID"], "EventSourceMappingArn": out["EventSourceMappingArn"]}),
            data: Value::Null,
        })
    }
    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        let mut body = Map::new();
        body.insert("FunctionName".into(), new["FunctionName"].clone());
        for k in MAPPING {
            if old[*k] != new[*k] {
                let v = match (&new[*k], *k) {
                    (Value::Null, "BatchSize") => json!(10),
                    (Value::Null, "Enabled") => json!(true),
                    (Value::Null, "MaximumBatchingWindowInSeconds") => json!(0),
                    (Value::Null, "FunctionResponseTypes") => json!([]),
                    (Value::Null, _) => json!({}),
                    (v, k) => mapping_value(k, v),
                };
                body.insert((*k).into(), v);
            }
        }
        api.rest(
            "lambda",
            "UpdateEventSourceMapping",
            &[("UUID", &current.id)],
            Value::Object(body),
        )
        .await
        .map_err(fail)?;
        Ok(current.clone())
    }
    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "Lambda",
            api.rest(
                "lambda",
                "DeleteEventSourceMapping",
                &[("UUID", &current.id)],
                Value::Null,
            )
            .await,
        )
    }
}
