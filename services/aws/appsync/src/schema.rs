//! The schema of an API, kept as its SDL text. `CreateType` and friends edit that text.

use crate::{bad, missing, page, AppSync};
use base64::Engine as _;
use bytes::Bytes;
use mcle_cloud_aws::appsync::scalars;
use mcle_engine_graphql as graphql;
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};

const MAX_SCHEMA: usize = 1 << 20;

const TYPE_QUERY: &str = "query T($name: String!) { __type(name: $name) { kind name description
  fields(includeDeprecated: true) { name description type { ...T } args { name type { ...T } defaultValue } isDeprecated deprecationReason }
  inputFields { name description type { ...T } defaultValue } interfaces { name kind }
  enumValues(includeDeprecated: true) { name description isDeprecated deprecationReason } possibleTypes { name kind } } }
  fragment T on __Type { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name } } } } } }";

const SCHEMA_QUERY: &str = "{ __schema { queryType { name } mutationType { name } subscriptionType { name }
  types { kind name description
    fields(includeDeprecated: true) { name description args { ...I } type { ...T } isDeprecated deprecationReason }
    inputFields { ...I } interfaces { ...T } enumValues(includeDeprecated: true) { name description isDeprecated deprecationReason } possibleTypes { ...T } }
  directives { name description locations args { ...I } } } }
  fragment I on __InputValue { name description type { ...T } defaultValue }
  fragment T on __Type { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name } } } } } } }";

struct Nothing;

#[async_trait::async_trait]
impl graphql::Resolve for Nothing {
    async fn resolve(&mut self, _: graphql::FieldRequest<'_>) -> Option<graphql::Failure> {
        None
    }
}

/// Runs one of the introspection queries above against `sdl`.
async fn introspect(
    sdl: &str,
    query: &str,
    variables: Map<String, Value>,
) -> Result<Value, CloudError> {
    let schema = graphql::Schema::parse(sdl, &scalars())
        .map_err(|e| bad(format!("The schema is not complete: {}", e.message)))?;
    let doc = graphql::parse_document(query).map_err(|e| CloudError::internal(e.message))?;
    let out = graphql::execute(&schema, &doc, None, &variables, &mut Nothing).await;
    out.data
        .ok_or_else(|| CloudError::internal("introspection failed"))
}

fn definitions(sdl: &str) -> Result<Vec<graphql::TypeDef>, CloudError> {
    graphql::parse_types(sdl).map_err(|e| bad(format!("The schema does not parse: {e}")))
}

/// The one type definition a `definition` member holds.
fn given_type(input: &OpInput) -> Result<(String, graphql::TypeDef), CloudError> {
    let format = input.body["format"].as_str().unwrap_or("SDL");
    if format != "SDL" {
        return Err(bad("MCLE accepts type definitions only in SDL format."));
    }
    let text = input.body["definition"]
        .as_str()
        .ok_or_else(|| bad("definition is required"))?;
    let def = graphql::parse_type_definition(text)
        .map_err(|e| bad(format!("Invalid type definition: {e}")))?;
    Ok((text.to_string(), def))
}

impl AppSync {
    fn record(&self, ctx: &RequestContext, api: &str) -> Value {
        self.records
            .schemas
            .get(&ctx.sandbox, api)
            .unwrap_or_else(|| json!({"sdl": "", "definitions": {}, "status": "NOT_APPLICABLE"}))
    }

    pub(crate) fn sdl(&self, ctx: &RequestContext, api: &str) -> String {
        self.record(ctx, api)["sdl"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    pub(crate) fn start_schema(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (api, _) = self.api(ctx, input)?;
        let sdl = input.body["definition"]
            .as_str()
            .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
            .and_then(|b| String::from_utf8(b).ok())
            .ok_or_else(|| bad("definition must be the base64 of a schema document"))?;
        if sdl.len() > MAX_SCHEMA {
            return Err(bad("the schema is larger than 1 MB"));
        }
        let mut record = self.record(ctx, &api);
        match graphql::Schema::parse(&sdl, &scalars()) {
            Ok(_) => {
                record = json!({"sdl": sdl, "definitions": {}, "status": "SUCCESS",
                    "details": "Successfully created schema."});
            }
            Err(e) => {
                record["status"] = json!("FAILED");
                record["details"] = json!(format!("Failed to parse schema document: {e}"));
            }
        }
        self.records.schemas.put(&ctx.sandbox, &api, &record)?;
        Ok(json!({ "status": "PROCESSING" }))
    }

    pub(crate) fn schema_status(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (api, _) = self.api(ctx, input)?;
        let record = self.record(ctx, &api);
        let mut out = json!({ "status": record["status"] });
        if !record["details"].is_null() {
            out["details"] = record["details"].clone();
        }
        Ok(out)
    }

    pub(crate) async fn introspection_schema(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (api, _) = self.api(ctx, input)?;
        if input.query("includeDirectives") == Some("false") {
            return Err(bad("MCLE cannot return the schema without its directives."));
        }
        let sdl = self.sdl(ctx, &api);
        if sdl.is_empty() {
            return Err(missing("The API has no schema."));
        }
        let data = match input.query("format") {
            Some("SDL") => sdl,
            Some("JSON") => introspect(&sdl, SCHEMA_QUERY, Map::new())
                .await?
                .to_string(),
            _ => return Err(bad("format must be SDL or JSON")),
        };
        Ok(OpOutput {
            status: 200,
            headers: vec![("content-type".into(), "application/octet-stream".into())],
            body: Body::Bytes {
                content_type: "application/octet-stream".into(),
                data: Bytes::from(data),
            },
        })
    }

    async fn type_view(
        &self,
        api: &Value,
        record: &Value,
        def: &graphql::TypeDef,
        format: &str,
    ) -> Result<Value, CloudError> {
        let sdl = record["sdl"].as_str().unwrap_or_default();
        let definition = match format {
            "SDL" => match record["definitions"][&def.name].as_str() {
                Some(verbatim) => verbatim.to_string(),
                None => sdl.get(def.span.0..def.span.1).unwrap_or_default().into(),
            },
            "JSON" => {
                let mut vars = Map::new();
                vars.insert("name".into(), json!(def.name));
                introspect(sdl, TYPE_QUERY, vars).await?["__type"].to_string()
            }
            _ => return Err(bad("format must be SDL or JSON")),
        };
        let mut out = json!({
            "name": def.name,
            "arn": format!("{}/types/{}", api["arn"].as_str().unwrap_or_default(), def.name),
            "definition": definition,
            "format": format,
        });
        if let Some(d) = &def.description {
            out["description"] = json!(d);
        }
        Ok(out)
    }

    pub(crate) async fn get_type(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, api) = self.api(ctx, input)?;
        let name = input.param("typeName").unwrap_or_default();
        let record = self.record(ctx, &key);
        let def = definitions(record["sdl"].as_str().unwrap_or_default())?
            .into_iter()
            .find(|d| d.name == name)
            .ok_or_else(|| missing(format!("Type {name} not found.")))?;
        let format = input.query("format").unwrap_or("SDL");
        let view = self.type_view(&api, &record, &def, format).await?;
        Ok(json!({ "type": view }))
    }

    pub(crate) async fn list_types(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, api) = self.api(ctx, input)?;
        let record = self.record(ctx, &key);
        let format = input.query("format").unwrap_or("SDL");
        let mut items = Vec::new();
        for def in definitions(record["sdl"].as_str().unwrap_or_default())? {
            let view = self.type_view(&api, &record, &def, format).await?;
            items.push((def.name.clone(), view));
        }
        items.sort_by(|a, b| a.0.cmp(&b.0));
        items.dedup_by(|a, b| a.0 == b.0);
        page(input, "types", items)
    }

    #[allow(clippy::too_many_arguments)]
    fn save_type(
        &self,
        ctx: &RequestContext,
        key: &str,
        api: &Value,
        mut record: Value,
        sdl: String,
        def: &graphql::TypeDef,
        text: &str,
    ) -> Result<Value, CloudError> {
        if sdl.len() > MAX_SCHEMA {
            return Err(bad("the schema is larger than 1 MB"));
        }
        definitions(&sdl)?;
        record["sdl"] = json!(sdl);
        record["definitions"][&def.name] = json!(text);
        self.records.schemas.put(&ctx.sandbox, key, &record)?;
        let mut view = json!({
            "name": def.name,
            "arn": format!("{}/types/{}", api["arn"].as_str().unwrap_or_default(), def.name),
            "definition": text,
            "format": "SDL",
        });
        if let Some(d) = &def.description {
            view["description"] = json!(d);
        }
        Ok(json!({ "type": view }))
    }

    pub(crate) fn create_type(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, api) = self.api(ctx, input)?;
        let (text, def) = given_type(input)?;
        let record = self.record(ctx, &key);
        let old = record["sdl"].as_str().unwrap_or_default();
        if definitions(old)?.iter().any(|d| d.name == def.name) {
            return Err(bad(format!("Type {} already exists.", def.name)));
        }
        let sdl = format!("{old}\n{text}\n");
        self.save_type(ctx, &key, &api, record.clone(), sdl, &def, &text)
    }

    pub(crate) fn update_type(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, api) = self.api(ctx, input)?;
        let name = input.param("typeName").unwrap_or_default();
        let (text, def) = given_type(input)?;
        if def.name != name {
            return Err(bad("the definition names another type"));
        }
        let record = self.record(ctx, &key);
        let old = record["sdl"].as_str().unwrap_or_default();
        let span = definitions(old)?
            .into_iter()
            .find(|d| d.name == name)
            .ok_or_else(|| missing(format!("Type {name} not found.")))?
            .span;
        let mut sdl = old.to_string();
        sdl.replace_range(span.0..span.1, &text);
        self.save_type(ctx, &key, &api, record.clone(), sdl, &def, &text)
    }

    pub(crate) fn delete_type(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, _) = self.api(ctx, input)?;
        let name = input.param("typeName").unwrap_or_default();
        let mut record = self.record(ctx, &key);
        let mut sdl = record["sdl"].as_str().unwrap_or_default().to_string();
        let mut spans: Vec<(usize, usize)> = definitions(&sdl)?
            .into_iter()
            .filter(|d| d.name == name)
            .map(|d| d.span)
            .collect();
        if spans.is_empty() {
            return Err(missing(format!("Type {name} not found.")));
        }
        spans.sort_unstable();
        for (from, to) in spans.into_iter().rev() {
            sdl.replace_range(from..to, "");
        }
        record["sdl"] = json!(sdl);
        if let Some(d) = record["definitions"].as_object_mut() {
            d.remove(name);
        }
        self.records.schemas.put(&ctx.sandbox, &key, &record)?;
        Ok(json!({}))
    }

    /// Whether the schema declares `field` on the type `name`.
    pub(crate) fn has_field(
        &self,
        ctx: &RequestContext,
        api: &str,
        name: &str,
        field: &str,
    ) -> Result<(), CloudError> {
        definitions(&self.sdl(ctx, api))?
            .iter()
            .any(|d| d.name == name && d.field(field).is_some())
            .then_some(())
            .ok_or_else(|| missing(format!("No field named {field} found on type {name}.")))
    }
}
