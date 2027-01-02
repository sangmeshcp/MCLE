//! Data sources, functions, resolvers and `EvaluateCode`.

use crate::{bad, location, missing, only, page, valid_name, AppSync};
use mcle_cloud_aws::appsync as shared;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Map, Value};

const MAX_CODE: usize = 32 * 1024;
const MAX_FUNCTIONS: usize = 10;

fn check_runtime(runtime: &Value) -> Result<(), CloudError> {
    if runtime["name"] != "APPSYNC_JS" || runtime["runtimeVersion"] != "1.0.0" {
        return Err(bad("runtime must be APPSYNC_JS version 1.0.0"));
    }
    Ok(())
}

/// The members of a resolver or function that MCLE would have to act on and does not.
fn unsupported(body: &Value) -> Result<(), CloudError> {
    for member in ["requestMappingTemplate", "responseMappingTemplate"] {
        if body[member].as_str().is_some_and(|t| !t.trim().is_empty()) {
            return Err(bad(format!(
                "MCLE does not run VTL mapping templates ({member}); use the APPSYNC_JS runtime."
            )));
        }
    }
    for (member, why) in [
        ("syncConfig", "conflict detection"),
        ("cachingConfig", "caching"),
    ] {
        if !body[member].is_null() {
            return Err(bad(format!("MCLE does not support {why} ({member}).")));
        }
    }
    if body["maxBatchSize"].as_i64().is_some_and(|n| n > 0) {
        return Err(bad("MCLE does not batch invocations (maxBatchSize)."));
    }
    if body["metricsConfig"] == "ENABLED" {
        return Err(bad(
            "MCLE does not publish resolver or data source metrics.",
        ));
    }
    Ok(())
}

/// The runtime and code of a resolver or function, when it has them.
fn code(body: &Value) -> Result<Option<(Value, String)>, CloudError> {
    let code = body["code"].as_str().unwrap_or_default();
    match (code.is_empty(), body["runtime"].is_null()) {
        (true, true) => Ok(None),
        (false, false) => {
            check_runtime(&body["runtime"])?;
            if code.len() > MAX_CODE {
                return Err(bad("code is larger than 32 KB"));
            }
            Ok(Some((body["runtime"].clone(), code.to_string())))
        }
        _ => Err(bad("runtime and code must be given together")),
    }
}

impl AppSync {
    /// Loads new code, to refuse what does not parse or export its handlers. Without Node.js
    /// the code is only checked when it runs.
    pub(crate) async fn check_code(&self, input: &OpInput) -> Result<(), CloudError> {
        let Ok(Some((_, code))) = code(&input.body) else {
            return Ok(());
        };
        match shared::run(&self.host, &code, "check", &Value::Null).await {
            Ok(answer) => match answer["codeErrors"].as_array() {
                Some(errors) => {
                    let all: Vec<&str> =
                        errors.iter().filter_map(|e| e["value"].as_str()).collect();
                    Err(bad(format!(
                        "The code contains one or more errors: {}",
                        all.join("; ")
                    )))
                }
                None => Ok(()),
            },
            Err(_) => Ok(()),
        }
    }

    pub(crate) async fn evaluate_code(&self, input: &OpInput) -> Result<Value, CloudError> {
        let b = &input.body;
        check_runtime(&b["runtime"])?;
        let code = b["code"].as_str().ok_or_else(|| bad("code is required"))?;
        if code.len() > MAX_CODE {
            return Err(bad("code is larger than 32 KB"));
        }
        let mut context: Map<String, Value> = b["context"]
            .as_str()
            .and_then(|c| serde_json::from_str(c).ok())
            .ok_or_else(|| bad("context must be a JSON object in a string"))?;
        let phase = b["function"].as_str().unwrap_or("request");
        if !["request", "response"].contains(&phase) {
            return Err(bad("function must be request or response"));
        }
        let args = context
            .get("arguments")
            .or_else(|| context.get("args"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        context.insert("args".into(), args);
        context.entry("stash").or_insert_with(|| json!({}));
        let answer = shared::run(&self.host, code, phase, &Value::Object(context))
            .await
            .map_err(|e| CloudError::internal(e.0).with_code("InternalFailureException"))?;
        let mut out = json!({ "logs": answer["logs"] });
        if let Some(errors) = answer["codeErrors"].as_array() {
            out["error"] = json!({
                "message": "The code contains one or more errors.",
                "codeErrors": errors,
            });
        } else if let Some(failed) = answer["failed"].as_str() {
            out["error"] = json!({ "message": failed });
        } else if !answer["error"].is_null() {
            out["error"] = json!({ "message": answer["error"]["message"] });
        } else {
            let result = answer.get("result").cloned().unwrap_or(Value::Null);
            out["evaluationResult"] = json!(result.to_string());
            out["stash"] = json!(answer["stash"].to_string());
        }
        if answer["errors"].as_array().is_some_and(|e| !e.is_empty()) {
            out["outErrors"] = json!(answer["errors"].to_string());
        }
        Ok(out)
    }

    pub(crate) fn put_data_source(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        create: bool,
    ) -> Result<Value, CloudError> {
        let (api, doc) = self.api(ctx, input)?;
        let b = &input.body;
        let name = match create {
            true => b["name"].as_str(),
            false => input.param("name"),
        }
        .unwrap_or_default();
        valid_name(name)?;
        let key = format!("{api}/{name}");
        let existing = self.records.data_sources.get(&ctx.sandbox, &key);
        match (&existing, create) {
            (Some(_), true) => {
                return Err(bad(format!("DataSource with name {name} already exists.")))
            }
            (None, false) => return Err(missing(format!("No data source named {name}."))),
            _ => {}
        }
        let kind = b["type"].as_str().ok_or_else(|| bad("type is required"))?;
        let (member, required) = match kind {
            "NONE" => (None, None),
            "AWS_LAMBDA" => (Some("lambdaConfig"), Some("lambdaFunctionArn")),
            "AMAZON_DYNAMODB" => (Some("dynamodbConfig"), Some("tableName")),
            _ => {
                return Err(bad(format!(
                "MCLE resolves only NONE, AWS_LAMBDA and AMAZON_DYNAMODB data sources, not {kind}."
            )))
            }
        };
        if b["metricsConfig"] == "ENABLED" {
            return Err(bad(
                "MCLE does not publish resolver or data source metrics.",
            ));
        }
        let mut record = only(b, &["description", "serviceRoleArn"]);
        if let (Some(member), Some(required)) = (member, required) {
            let config = &b[member];
            if config[required].as_str().is_none_or(str::is_empty) {
                return Err(bad(format!("{member}.{required} is required")));
            }
            if config["useCallerCredentials"] == true {
                return Err(bad("MCLE does not support useCallerCredentials."));
            }
            if config["versioned"] == true || !config["deltaSyncConfig"].is_null() {
                return Err(bad("MCLE does not support versioned data sources."));
            }
            if record.get("serviceRoleArn").is_none() {
                return Err(bad("serviceRoleArn is required for this data source type"));
            }
            record.insert(member.into(), config.clone());
        }
        record.insert("name".into(), json!(name));
        record.insert("type".into(), json!(kind));
        record.insert(
            "dataSourceArn".into(),
            json!(format!(
                "{}/datasources/{name}",
                doc["arn"].as_str().unwrap_or_default()
            )),
        );
        let record = Value::Object(record);
        self.records.data_sources.put(&ctx.sandbox, &key, &record)?;
        Ok(json!({ "dataSource": record }))
    }

    fn data_source(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(String, Value), CloudError> {
        let (api, _) = self.api(ctx, input)?;
        let name = input.param("name").unwrap_or_default();
        let key = format!("{api}/{name}");
        let found = self.records.data_sources.get(&ctx.sandbox, &key);
        found
            .map(|r| (key, r))
            .ok_or_else(|| missing(format!("No data source named {name}.")))
    }

    pub(crate) fn get_data_source(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (_, record) = self.data_source(ctx, input)?;
        Ok(json!({ "dataSource": record }))
    }

    pub(crate) fn list_data_sources(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (api, _) = self.api(ctx, input)?;
        let items = self
            .records
            .data_sources
            .list(&ctx.sandbox, &format!("{api}/"));
        page(input, "dataSources", items)
    }

    pub(crate) fn delete_data_source(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, _) = self.data_source(ctx, input)?;
        self.records.data_sources.delete(&ctx.sandbox, &key);
        Ok(json!({}))
    }

    fn require_source(
        &self,
        ctx: &RequestContext,
        api: &str,
        name: &str,
    ) -> Result<Value, CloudError> {
        self.records
            .data_sources
            .get(&ctx.sandbox, &format!("{api}/{name}"))
            .ok_or_else(|| missing(format!("No data source named {name}.")))
    }

    pub(crate) fn put_function(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        create: bool,
    ) -> Result<Value, CloudError> {
        let (api, _) = self.api(ctx, input)?;
        let b = &input.body;
        let id = match create {
            true => self.new_id(),
            false => self.function(ctx, input)?.1["functionId"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        };
        let name = b["name"].as_str().unwrap_or_default();
        valid_name(name)?;
        unsupported(b)?;
        let source = b["dataSourceName"]
            .as_str()
            .ok_or_else(|| bad("dataSourceName is required"))?;
        self.require_source(ctx, &api, source)?;
        let Some((runtime, code)) = code(b)? else {
            return Err(bad("A function needs the APPSYNC_JS runtime and code."));
        };
        let (account, region) = location(ctx);
        let api_id = api.rsplit('/').next().unwrap_or_default();
        let mut record = only(b, &["description"]);
        record.insert("functionId".into(), json!(id));
        record.insert(
            "functionArn".into(),
            json!(format!(
                "arn:aws:appsync:{region}:{account}:apis/{api_id}/functions/{id}"
            )),
        );
        record.insert("name".into(), json!(name));
        record.insert("dataSourceName".into(), json!(source));
        record.insert("runtime".into(), runtime);
        record.insert("code".into(), json!(code));
        record.insert("maxBatchSize".into(), json!(0));
        let record = Value::Object(record);
        self.records
            .functions
            .put(&ctx.sandbox, &format!("{api}/{id}"), &record)?;
        Ok(json!({ "functionConfiguration": record }))
    }

    fn function(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(String, Value), CloudError> {
        let (api, _) = self.api(ctx, input)?;
        let id = input.param("functionId").unwrap_or_default();
        let key = format!("{api}/{id}");
        let found = self.records.functions.get(&ctx.sandbox, &key);
        found
            .map(|r| (key, r))
            .ok_or_else(|| missing(format!("No function with id {id}.")))
    }

    pub(crate) fn get_function(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (_, record) = self.function(ctx, input)?;
        Ok(json!({ "functionConfiguration": record }))
    }

    pub(crate) fn list_functions(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (api, _) = self.api(ctx, input)?;
        let items = self
            .records
            .functions
            .list(&ctx.sandbox, &format!("{api}/"));
        page(input, "functions", items)
    }

    /// The resolvers of the API `api` whose pipeline runs `function`.
    fn using(&self, ctx: &RequestContext, api: &str, function: &str) -> Vec<(String, Value)> {
        self.records
            .resolvers
            .list(&ctx.sandbox, &format!("{api}/"))
            .into_iter()
            .filter(|(_, r)| {
                r["pipelineConfig"]["functions"]
                    .as_array()
                    .is_some_and(|f| f.iter().any(|x| x == function))
            })
            .collect()
    }

    pub(crate) fn delete_function(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, record) = self.function(ctx, input)?;
        let (api, id) = key.rsplit_once('/').unwrap_or_default();
        if !self.using(ctx, api, id).is_empty() {
            return Err(bad(format!(
                "Cannot delete a function which is currently used by a resolver: {}.",
                record["name"].as_str().unwrap_or(id)
            )));
        }
        self.records.functions.delete(&ctx.sandbox, &key);
        Ok(json!({}))
    }

    pub(crate) fn list_by_function(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, _) = self.function(ctx, input)?;
        let (api, id) = key.rsplit_once('/').unwrap_or_default();
        page(input, "resolvers", self.using(ctx, api, id))
    }

    pub(crate) fn put_resolver(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        create: bool,
    ) -> Result<Value, CloudError> {
        let (api, doc) = self.api(ctx, input)?;
        let b = &input.body;
        let type_name = input.param("typeName").unwrap_or_default();
        let field = match create {
            true => b["fieldName"].as_str(),
            false => input.param("fieldName"),
        }
        .unwrap_or_default();
        let key = format!("{api}/{type_name}.{field}");
        let existing = self.records.resolvers.get(&ctx.sandbox, &key);
        match (&existing, create) {
            (Some(_), true) => return Err(bad("Only one resolver is allowed per field.")),
            (None, false) => return Err(missing(format!("No resolver on {type_name}.{field}."))),
            _ => {}
        }
        self.has_field(ctx, &api, type_name, field)?;
        unsupported(b)?;
        let code = code(b)?;
        let kind = b["kind"].as_str().unwrap_or("UNIT");
        let mut record = Map::new();
        match kind {
            "UNIT" => {
                let source = b["dataSourceName"]
                    .as_str()
                    .ok_or_else(|| bad("dataSourceName is required for a UNIT resolver"))?;
                let found = self.require_source(ctx, &api, source)?;
                if code.is_none() && found["type"] != "AWS_LAMBDA" {
                    return Err(bad(
                        "Only a Lambda data source can be resolved without APPSYNC_JS code.",
                    ));
                }
                record.insert("dataSourceName".into(), json!(source));
            }
            "PIPELINE" => {
                if code.is_none() {
                    return Err(bad("A pipeline resolver needs APPSYNC_JS code."));
                }
                let functions = b["pipelineConfig"]["functions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if functions.len() > MAX_FUNCTIONS {
                    return Err(bad("a pipeline runs at most 10 functions"));
                }
                for f in &functions {
                    let id = f.as_str().unwrap_or_default();
                    self.records
                        .functions
                        .get(&ctx.sandbox, &format!("{api}/{id}"))
                        .ok_or_else(|| missing(format!("No function with id {id}.")))?;
                }
                record.insert("pipelineConfig".into(), json!({ "functions": functions }));
            }
            _ => return Err(bad("kind must be UNIT or PIPELINE")),
        }
        if let Some((runtime, code)) = code {
            record.insert("runtime".into(), runtime);
            record.insert("code".into(), json!(code));
        }
        record.insert("typeName".into(), json!(type_name));
        record.insert("fieldName".into(), json!(field));
        record.insert("kind".into(), json!(kind));
        record.insert("maxBatchSize".into(), json!(0));
        record.insert(
            "resolverArn".into(),
            json!(format!(
                "{}/types/{type_name}/resolvers/{field}",
                doc["arn"].as_str().unwrap_or_default()
            )),
        );
        let record = Value::Object(record);
        self.records.resolvers.put(&ctx.sandbox, &key, &record)?;
        Ok(json!({ "resolver": record }))
    }

    fn resolver(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(String, Value), CloudError> {
        let (api, _) = self.api(ctx, input)?;
        let type_name = input.param("typeName").unwrap_or_default();
        let field = input.param("fieldName").unwrap_or_default();
        let key = format!("{api}/{type_name}.{field}");
        let found = self.records.resolvers.get(&ctx.sandbox, &key);
        found
            .map(|r| (key, r))
            .ok_or_else(|| missing(format!("No resolver on {type_name}.{field}.")))
    }

    pub(crate) fn get_resolver(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (_, record) = self.resolver(ctx, input)?;
        Ok(json!({ "resolver": record }))
    }

    pub(crate) fn list_resolvers(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (api, _) = self.api(ctx, input)?;
        let type_name = input.param("typeName").unwrap_or_default();
        let items = self
            .records
            .resolvers
            .list(&ctx.sandbox, &format!("{api}/{type_name}."));
        page(input, "resolvers", items)
    }

    pub(crate) fn delete_resolver(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, _) = self.resolver(ctx, input)?;
        self.records.resolvers.delete(&ctx.sandbox, &key);
        Ok(json!({}))
    }
}
