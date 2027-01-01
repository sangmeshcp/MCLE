//! GraphQL APIs, their keys, environment variables and tags.

use crate::{bad, location, missing, only, page, AppSync};
use mcle_cloud_aws::appsync::graphql_endpoint;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Map, Value};

const MODES: [&str; 4] = [
    "API_KEY",
    "AWS_IAM",
    "AMAZON_COGNITO_USER_POOLS",
    "AWS_LAMBDA",
];
const DAY: i64 = 86_400;

/// The provider settings an authentication mode needs, checked.
fn provider(source: &Value, primary: bool) -> Result<(String, Map<String, Value>), CloudError> {
    let mode = source["authenticationType"]
        .as_str()
        .ok_or_else(|| bad("authenticationType is required"))?;
    if mode == "OPENID_CONNECT" {
        return Err(bad("MCLE does not support OPENID_CONNECT authorization."));
    }
    if !MODES.contains(&mode) {
        return Err(bad(format!(
            "authenticationType {mode} is not one of {MODES:?}"
        )));
    }
    let mut out = Map::new();
    if mode == "AMAZON_COGNITO_USER_POOLS" {
        let config = &source["userPoolConfig"];
        if config["userPoolId"].as_str().is_none_or(str::is_empty)
            || config["awsRegion"].as_str().is_none_or(str::is_empty)
        {
            return Err(bad("userPoolConfig needs userPoolId and awsRegion"));
        }
        if primary && !matches!(config["defaultAction"].as_str(), Some("ALLOW" | "DENY")) {
            return Err(bad("userPoolConfig.defaultAction must be ALLOW or DENY"));
        }
        if let Some(pattern) = config["appIdClientRegex"].as_str() {
            let plain = pattern
                .trim_start_matches('^')
                .trim_end_matches('$')
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'|' || c == b'_' || c == b'-');
            if !plain {
                return Err(bad(
                    "MCLE supports appIdClientRegex only as client ids separated by '|'",
                ));
            }
        }
        out.insert("userPoolConfig".into(), config.clone());
    }
    if mode == "AWS_LAMBDA" {
        let config = &source["lambdaAuthorizerConfig"];
        if config["authorizerUri"]
            .as_str()
            .is_none_or(|a| !a.starts_with("arn:"))
        {
            return Err(bad(
                "lambdaAuthorizerConfig.authorizerUri must be a function ARN",
            ));
        }
        if !config["identityValidationExpression"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
        {
            return Err(bad("MCLE does not support identityValidationExpression"));
        }
        out.insert("lambdaAuthorizerConfig".into(), config.clone());
    }
    Ok((mode.to_string(), out))
}

/// The settings of a Create or Update request, which replaces them all.
fn settings(body: &Value) -> Result<Map<String, Value>, CloudError> {
    let name = body["name"].as_str().unwrap_or_default();
    if name.trim().is_empty() || name.len() > 65536 {
        return Err(bad("name is required"));
    }
    for (member, why) in [
        ("openIDConnectConfig", "OpenID Connect"),
        ("logConfig", "request logging to CloudWatch"),
        ("mergedApiExecutionRoleArn", "merged APIs"),
        ("enhancedMetricsConfig", "enhanced metrics"),
    ] {
        if !body[member].is_null() {
            return Err(bad(format!("MCLE does not support {why} ({member}).")));
        }
    }
    if body["xrayEnabled"] == true {
        return Err(bad("MCLE does not support X-Ray tracing of AppSync APIs."));
    }
    let (mode, config) = provider(body, true)?;
    let mut out = only(body, &["name", "ownerContact"]);
    out.insert("authenticationType".into(), json!(mode));
    out.extend(config);
    let mut seen = vec![mode];
    let mut more = Vec::new();
    for p in body["additionalAuthenticationProviders"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let (mode, mut config) = provider(p, false)?;
        let repeatable = mode == "AMAZON_COGNITO_USER_POOLS";
        if seen.contains(&mode) && !repeatable {
            return Err(bad(format!("{mode} is configured more than once")));
        }
        seen.push(mode.clone());
        config.insert("authenticationType".into(), json!(mode));
        more.push(Value::Object(config));
    }
    out.insert("additionalAuthenticationProviders".into(), json!(more));
    let introspection = body["introspectionConfig"].as_str().unwrap_or("ENABLED");
    if !["ENABLED", "DISABLED"].contains(&introspection) {
        return Err(bad("introspectionConfig must be ENABLED or DISABLED"));
    }
    out.insert("introspectionConfig".into(), json!(introspection));
    for (member, max) in [("queryDepthLimit", 75), ("resolverCountLimit", 10_000)] {
        let n = match &body[member] {
            Value::Null => 0,
            v => v
                .as_i64()
                .filter(|n| (0..=max).contains(n))
                .ok_or_else(|| bad(format!("{member} must be from 0 to {max}")))?,
        };
        out.insert(member.into(), json!(n));
    }
    out.insert("xrayEnabled".into(), json!(false));
    Ok(out)
}

impl AppSync {
    pub(crate) fn create_api(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        if b["apiType"].as_str().is_some_and(|t| t != "GRAPHQL") {
            return Err(bad("MCLE does not support merged APIs."));
        }
        if b["visibility"].as_str().is_some_and(|v| v != "GLOBAL") {
            return Err(bad("MCLE does not support private APIs."));
        }
        let mut api = settings(b)?;
        let (account, region) = location(ctx);
        let id = self.new_id();
        let public = &ctx.public_base_url;
        let graphql = graphql_endpoint(public, &id);
        api.insert("apiId".into(), json!(id));
        api.insert(
            "arn".into(),
            json!(format!("arn:aws:appsync:{region}:{account}:apis/{id}")),
        );
        api.insert("uris".into(), json!({ "GRAPHQL": graphql }));
        api.insert("apiType".into(), json!("GRAPHQL"));
        api.insert("visibility".into(), json!("GLOBAL"));
        api.insert("owner".into(), json!(account));
        api.insert("tags".into(), tags(&b["tags"], Map::new())?);
        let api = Value::Object(api);
        let key = format!("{account}/{region}/{id}");
        self.records.apis.put(&ctx.sandbox, &key, &api)?;
        Ok(json!({ "graphqlApi": api }))
    }

    pub(crate) fn get_api(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (_, api) = self.api(ctx, input)?;
        Ok(json!({ "graphqlApi": api }))
    }

    pub(crate) fn list_apis(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (account, region) = location(ctx);
        let items = match input.query("apiType") {
            Some("MERGED") => Vec::new(),
            _ => self
                .records
                .apis
                .list(&ctx.sandbox, &format!("{account}/{region}/")),
        };
        page(input, "graphqlApis", items)
    }

    pub(crate) fn update_api(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, old) = self.api(ctx, input)?;
        let mut api = settings(&input.body)?;
        for member in [
            "apiId",
            "arn",
            "uris",
            "apiType",
            "visibility",
            "owner",
            "tags",
            "environmentVariables",
        ] {
            if !old[member].is_null() {
                api.insert(member.into(), old[member].clone());
            }
        }
        let api = Value::Object(api);
        self.records.apis.put(&ctx.sandbox, &key, &api)?;
        Ok(json!({ "graphqlApi": api }))
    }

    pub(crate) fn delete_api(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, _) = self.api(ctx, input)?;
        let sb = &ctx.sandbox;
        let under = format!("{key}/");
        let r = &self.records;
        for store in [&r.keys, &r.data_sources, &r.functions, &r.resolvers] {
            for (k, _) in store.list(sb, &under) {
                store.delete(sb, &k);
            }
        }
        r.schemas.delete(sb, &key);
        r.apis.delete(sb, &key);
        Ok(json!({}))
    }

    pub(crate) fn get_variables(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (_, api) = self.api(ctx, input)?;
        let variables = api
            .get("environmentVariables")
            .cloned()
            .unwrap_or_else(|| json!({}));
        Ok(json!({ "environmentVariables": variables }))
    }

    pub(crate) fn put_variables(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, mut api) = self.api(ctx, input)?;
        let given = input.body["environmentVariables"]
            .as_object()
            .ok_or_else(|| bad("environmentVariables is required"))?;
        if given.len() > 50 {
            return Err(bad("at most 50 environment variables are allowed"));
        }
        for (k, v) in given {
            let name = (2..=64).contains(&k.len())
                && k.starts_with(|c: char| c.is_ascii_alphabetic())
                && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_');
            if !name || v.as_str().is_none_or(|v| v.len() > 512) {
                return Err(bad(format!("invalid environment variable {k}")));
            }
        }
        api["environmentVariables"] = json!(given);
        self.records.apis.put(&ctx.sandbox, &key, &api)?;
        Ok(json!({ "environmentVariables": given }))
    }

    fn tagged(&self, ctx: &RequestContext, input: &OpInput) -> Result<(String, Value), CloudError> {
        let arn = input.param("resourceArn").unwrap_or_default();
        let id = arn.rsplit('/').next().unwrap_or_default();
        let (key, api) = self.api_by_id(ctx, id)?;
        if api["arn"] != arn {
            return Err(missing(format!("Resource {arn} not found.")));
        }
        Ok((key, api))
    }

    pub(crate) fn tag(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let (key, mut api) = self.tagged(ctx, input)?;
        let old = api["tags"].as_object().cloned().unwrap_or_default();
        api["tags"] = tags(&input.body["tags"], old)?;
        self.records.apis.put(&ctx.sandbox, &key, &api)?;
        Ok(json!({}))
    }

    pub(crate) fn untag(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let (key, mut api) = self.tagged(ctx, input)?;
        if let Some(tags) = api["tags"].as_object_mut() {
            for (k, v) in &input.query {
                if k == "tagKeys" {
                    tags.remove(v);
                }
            }
        }
        self.records.apis.put(&ctx.sandbox, &key, &api)?;
        Ok(json!({}))
    }

    pub(crate) fn list_tags(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (_, api) = self.tagged(ctx, input)?;
        Ok(json!({ "tags": api["tags"] }))
    }

    /// When a new key expires, on the hour, as AppSync rounds it.
    fn expiry(&self, requested: &Value) -> Result<i64, CloudError> {
        let now = self.host.clock.now().unix_timestamp();
        let at = match requested.as_i64().filter(|n| *n != 0) {
            None => now + 7 * DAY,
            Some(at) => at,
        };
        let at = at - at.rem_euclid(3600);
        if at < now + DAY - 3600 || at > now + 365 * DAY {
            return Err(
                CloudError::invalid("expires must be between 1 and 365 days from now")
                    .with_code("ApiKeyValidityOutOfBoundsException"),
            );
        }
        Ok(at)
    }

    pub(crate) fn create_key(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (api, _) = self.api(ctx, input)?;
        if self
            .records
            .keys
            .list(&ctx.sandbox, &format!("{api}/"))
            .len()
            >= 50
        {
            return Err(CloudError::invalid("an API can have at most 50 keys")
                .with_code("ApiKeyLimitExceededException"));
        }
        let expires = self.expiry(&input.body["expires"])?;
        let id = format!("da2-{}", self.new_id());
        let mut key = only(&input.body, &["description"]);
        key.insert("id".into(), json!(id));
        key.insert("expires".into(), json!(expires));
        key.insert("deletes".into(), json!(expires + 60 * DAY));
        let key = Value::Object(key);
        self.records
            .keys
            .put(&ctx.sandbox, &format!("{api}/{id}"), &key)?;
        Ok(json!({ "apiKey": key }))
    }

    pub(crate) fn list_keys(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (api, _) = self.api(ctx, input)?;
        let items = self.records.keys.list(&ctx.sandbox, &format!("{api}/"));
        page(input, "apiKeys", items)
    }

    fn key(&self, ctx: &RequestContext, input: &OpInput) -> Result<(String, Value), CloudError> {
        let (api, _) = self.api(ctx, input)?;
        let id = input.param("id").unwrap_or_default();
        let key = format!("{api}/{id}");
        let found = self.records.keys.get(&ctx.sandbox, &key);
        found
            .map(|k| (key, k))
            .ok_or_else(|| missing(format!("API key {id} not found.")))
    }

    pub(crate) fn update_key(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, mut record) = self.key(ctx, input)?;
        if let Some(d) = input.body.get("description").filter(|v| !v.is_null()) {
            record["description"] = d.clone();
        }
        if input.body["expires"].as_i64().is_some_and(|n| n != 0) {
            let expires = self.expiry(&input.body["expires"])?;
            record["expires"] = json!(expires);
            record["deletes"] = json!(expires + 60 * DAY);
        }
        self.records.keys.put(&ctx.sandbox, &key, &record)?;
        Ok(json!({ "apiKey": record }))
    }

    pub(crate) fn delete_key(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (key, _) = self.key(ctx, input)?;
        self.records.keys.delete(&ctx.sandbox, &key);
        Ok(json!({}))
    }
}

/// `old` with the tags of `given`.
fn tags(given: &Value, mut old: Map<String, Value>) -> Result<Value, CloudError> {
    for (k, v) in given.as_object().into_iter().flatten() {
        let ok = (1..=128).contains(&k.len())
            && !k.starts_with("aws:")
            && v.as_str().is_some_and(|v| v.len() <= 256);
        if !ok {
            return Err(bad(format!("invalid tag {k}")));
        }
        old.insert(k.clone(), v.clone());
    }
    if old.len() > 50 {
        return Err(bad("a resource can have at most 50 tags"));
    }
    Ok(Value::Object(old))
}
