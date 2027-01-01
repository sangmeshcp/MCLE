//! Documentation, gateway responses, client certificates, the account, usage, key import and
//! `TestInvokeMethod`.

use crate::patch::{self, members, Kind};
use crate::{bad_request, conflict, items, models, not_found, scope, without, ApiGateway};
use mcle_cloud_aws::apigw::{self, KEYS_NS, PLANS_NS, USAGE_NS};
use mcle_cloud_aws::{openapi, targets};
use mcle_sdk::{
    CallTarget, CloudError, CloudId, InternalCall, OpInput, OpOutput, Principal, RequestContext,
};
use serde_json::{json, Map, Value};

const ACCOUNT_NS: &str = "apigw-account";
const CERTIFICATES_NS: &str = "apigw-certificates";

/// Response types and the status each has unless one is set.
const RESPONSES: [(&str, &str); 21] = [
    ("ACCESS_DENIED", "403"),
    ("API_CONFIGURATION_ERROR", "500"),
    ("AUTHORIZER_CONFIGURATION_ERROR", "500"),
    ("AUTHORIZER_FAILURE", "500"),
    ("BAD_REQUEST_BODY", "400"),
    ("BAD_REQUEST_PARAMETERS", "400"),
    ("DEFAULT_4XX", ""),
    ("DEFAULT_5XX", ""),
    ("EXPIRED_TOKEN", "403"),
    ("INTEGRATION_FAILURE", "504"),
    ("INTEGRATION_TIMEOUT", "504"),
    ("INVALID_API_KEY", "403"),
    ("INVALID_SIGNATURE", "403"),
    ("MISSING_AUTHENTICATION_TOKEN", "403"),
    ("QUOTA_EXCEEDED", "429"),
    ("REQUEST_TOO_LARGE", "413"),
    ("RESOURCE_NOT_FOUND", "404"),
    ("THROTTLED", "429"),
    ("UNAUTHORIZED", "401"),
    ("UNSUPPORTED_MEDIA_TYPE", "415"),
    ("WAF_FILTERED", "403"),
];

const DEFAULT_TEMPLATE: &str = "{\"message\":$context.error.messageString}";

const PART_TYPES: [&str; 13] = [
    "API",
    "AUTHORIZER",
    "MODEL",
    "RESOURCE",
    "METHOD",
    "PATH_PARAMETER",
    "QUERY_PARAMETER",
    "REQUEST_HEADER",
    "REQUEST_BODY",
    "RESPONSE",
    "RESPONSE_HEADER",
    "RESPONSE_BODY",
    "INTEGRATION",
];

fn default_response(kind: &str, status: &str) -> Value {
    let mut r = json!({
        "responseType": kind,
        "responseParameters": {},
        "responseTemplates": {"application/json": DEFAULT_TEMPLATE},
        "defaultResponse": true,
    });
    if !status.is_empty() {
        r["statusCode"] = json!(status);
    }
    r
}

fn status_of(kind: &str) -> Result<&'static str, CloudError> {
    RESPONSES
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, s)| *s)
        .ok_or_else(|| bad_request(format!("Invalid gateway response type {kind}")))
}

/// A gateway response as stored, refusing what the data plane would not apply.
pub(crate) fn gateway_response(kind: &str, body: &Value) -> Result<Value, CloudError> {
    let mut r = default_response(kind, status_of(kind)?);
    r["defaultResponse"] = json!(false);
    if let Some(s) = body["statusCode"]
        .as_str()
        .map(str::to_string)
        .or_else(|| body["statusCode"].as_u64().map(|n| n.to_string()))
    {
        if !(s.len() == 3 && s.parse::<u16>().is_ok_and(|n| (200..600).contains(&n))) {
            return Err(bad_request("Invalid status code"));
        }
        r["statusCode"] = json!(s);
    }
    if let Some(p) = body["responseParameters"].as_object() {
        let literal = p.iter().all(|(k, v)| {
            k.starts_with("gatewayresponse.header.")
                && v.as_str()
                    .is_some_and(|v| v.len() >= 2 && v.starts_with('\'') && v.ends_with('\''))
        });
        if !literal {
            return Err(bad_request(
                "MCLE supports gateway response parameters that are 'static' headers only",
            ));
        }
        r["responseParameters"] = json!(p);
    }
    if let Some(t) = body["responseTemplates"].as_object() {
        for template in t.values() {
            let rest = template
                .as_str()
                .unwrap_or_default()
                .replace("$context.error.messageString", "")
                .replace("$context.error.message", "")
                .replace("$context.error.responseType", "");
            if rest.contains(['$', '#']) {
                return Err(bad_request(
                    "MCLE expands only $context.error variables in gateway response templates",
                ));
            }
        }
        r["responseTemplates"] = json!(t);
    }
    Ok(r)
}

/// A documentation part's location, with the defaults that make two spellings of it equal.
fn location(l: &Value) -> Result<Value, CloudError> {
    let kind = l["type"].as_str().unwrap_or_default();
    if !PART_TYPES.contains(&kind) {
        return Err(bad_request("Invalid documentation part type"));
    }
    let mut out = members(l);
    let below = !matches!(kind, "API" | "AUTHORIZER" | "MODEL");
    if below {
        out.entry("path").or_insert(json!("/"));
        if kind != "RESOURCE" {
            out.entry("method").or_insert(json!("*"));
        }
        if matches!(kind, "RESPONSE" | "RESPONSE_HEADER" | "RESPONSE_BODY") {
            out.entry("statusCode").or_insert(json!("*"));
        }
    }
    let named = matches!(
        kind,
        "AUTHORIZER"
            | "MODEL"
            | "PATH_PARAMETER"
            | "QUERY_PARAMETER"
            | "REQUEST_HEADER"
            | "RESPONSE_HEADER"
    );
    if named
        && out
            .get("name")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        return Err(bad_request(format!(
            "A {kind} documentation part needs a name"
        )));
    }
    Ok(Value::Object(out))
}

fn properties(v: &Value) -> Result<String, CloudError> {
    let text = match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(_)) => Ok(text),
        _ => Err(bad_request(
            "Documentation properties must be a JSON object",
        )),
    }
}

/// The fields of one CSV line, with quoted fields.
fn csv_line(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        let last = fields.len() - 1;
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                fields[last].push('"');
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(String::new()),
            c => fields[last].push(c),
        }
    }
    fields
}

fn parts_of(doc: &Value) -> Vec<Value> {
    doc["documentation"]["parts"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(_, p)| p.clone())
        .collect()
}

impl ApiGateway {
    pub(crate) fn documentation_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut doc = self.load(ctx, input.param("restApiId").unwrap_or_default())?;
        let part_id = input
            .param("documentationPartId")
            .unwrap_or_default()
            .to_string();
        let version = input
            .param("documentationVersion")
            .unwrap_or_default()
            .to_string();
        let part = |doc: &Value| {
            doc["documentation"]["parts"]
                .get(&part_id)
                .cloned()
                .ok_or_else(|| not_found("DocumentationPart", &part_id))
        };
        let documented = |doc: &Value| {
            doc["documentation"]["versions"]
                .get(&version)
                .cloned()
                .ok_or_else(|| not_found("Documentation version", &version))
        };
        Ok(match op {
            "CreateDocumentationPart" => {
                let at = location(&input.body["location"])?;
                let props = properties(&input.body["properties"])?;
                if parts_of(&doc).iter().any(|p| p["location"] == at) {
                    return Err(conflict(
                        "Documentation part already exists for this location",
                    ));
                }
                let id = self.id(6);
                let p = json!({"id": id, "location": at, "properties": props});
                doc["documentation"]["parts"][&id] = p.clone();
                self.save(ctx, &doc);
                OpOutput::json_status(201, p)
            }
            "GetDocumentationPart" => OpOutput::json(part(&doc)?),
            "GetDocumentationParts" => {
                let q = |k: &str| input.query(k);
                items(
                    parts_of(&doc)
                        .into_iter()
                        .filter(|p| {
                            let l = &p["location"];
                            q("type").is_none_or(|v| l["type"] == v)
                                && q("name").is_none_or(|v| l["name"] == v)
                                && q("path").is_none_or(|v| {
                                    l["path"].as_str().is_some_and(|p| p.starts_with(v))
                                })
                                && q("locationStatus").is_none_or(|v| v == "DOCUMENTED")
                        })
                        .collect(),
                )
            }
            "UpdateDocumentationPart" => {
                let mut p = part(&doc)?;
                patch::apply(
                    &mut p,
                    &input.body,
                    &[("properties", "properties", Kind::Text)],
                )?;
                p["properties"] = json!(properties(&p["properties"])?);
                doc["documentation"]["parts"][&part_id] = p.clone();
                self.save(ctx, &doc);
                OpOutput::json(p)
            }
            "DeleteDocumentationPart" => {
                part(&doc)?;
                if let Some(o) = doc["documentation"]["parts"].as_object_mut() {
                    o.remove(&part_id);
                }
                self.save(ctx, &doc);
                OpOutput::empty(202)
            }
            "ImportDocumentationParts" => {
                let spec = openapi::parse(&input.raw)
                    .map_err(|e| bad_request(format!("Invalid input: {e}")))?;
                let given = spec["x-amazon-apigateway-documentation"]["documentationParts"]
                    .as_array()
                    .cloned()
                    .ok_or_else(|| bad_request("The definition has no documentation parts"))?;
                if input.query("mode") == Some("overwrite") {
                    doc["documentation"]["parts"] = json!({});
                }
                let mut ids = Vec::new();
                for g in given {
                    let at = location(&g["location"])?;
                    let props = properties(&g["properties"])?;
                    let id = parts_of(&doc)
                        .iter()
                        .find(|p| p["location"] == at)
                        .and_then(|p| p["id"].as_str().map(str::to_string))
                        .unwrap_or_else(|| self.id(6));
                    doc["documentation"]["parts"][&id] =
                        json!({"id": id, "location": at, "properties": props});
                    ids.push(id);
                }
                self.save(ctx, &doc);
                OpOutput::json(json!({"ids": ids, "warnings": []}))
            }
            "CreateDocumentationVersion" => {
                let version = input.body["documentationVersion"]
                    .as_str()
                    .unwrap_or_default();
                if version.is_empty() {
                    return Err(bad_request("documentationVersion is required"));
                }
                if doc["documentation"]["versions"].get(version).is_some() {
                    return Err(conflict("Documentation version already exists"));
                }
                let mut v = json!({"version": version, "createdDate": self.now()});
                if let Some(d) = input.body["description"].as_str() {
                    v["description"] = json!(d);
                }
                if let Some(stage) = input.body["stageName"].as_str() {
                    if doc["stages"].get(stage).is_none() {
                        return Err(not_found("Stage", stage));
                    }
                    doc["stages"][stage]["documentationVersion"] = json!(version);
                }
                let mut stored = v.clone();
                stored["parts"] = json!(parts_of(&doc));
                doc["documentation"]["versions"][version] = stored;
                self.save(ctx, &doc);
                OpOutput::json_status(201, v)
            }
            "GetDocumentationVersion" => OpOutput::json(without(&documented(&doc)?, &["parts"])),
            "GetDocumentationVersions" => items(
                doc["documentation"]["versions"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(_, v)| without(v, &["parts"]))
                    .collect(),
            ),
            "UpdateDocumentationVersion" => {
                let mut v = documented(&doc)?;
                patch::apply(
                    &mut v,
                    &input.body,
                    &[("description", "description", Kind::Text)],
                )?;
                doc["documentation"]["versions"][&version] = v.clone();
                self.save(ctx, &doc);
                OpOutput::json(without(&v, &["parts"]))
            }
            _ => {
                documented(&doc)?;
                let used = doc["stages"].as_object().is_some_and(|s| {
                    s.values()
                        .any(|s| s["documentationVersion"] == version.as_str())
                });
                if used {
                    return Err(conflict("The documentation version is used by a stage"));
                }
                if let Some(o) = doc["documentation"]["versions"].as_object_mut() {
                    o.remove(&version);
                }
                self.save(ctx, &doc);
                OpOutput::empty(202)
            }
        })
    }

    pub(crate) fn gateway_response_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut doc = self.load(ctx, input.param("restApiId").unwrap_or_default())?;
        let kind = input.param("responseType").unwrap_or_default().to_string();
        let current = |doc: &Value, kind: &str, status: &str| {
            doc["gatewayResponses"]
                .get(kind)
                .cloned()
                .unwrap_or_else(|| default_response(kind, status))
        };
        if op == "GetGatewayResponses" {
            return Ok(items(
                RESPONSES.iter().map(|(k, s)| current(&doc, k, s)).collect(),
            ));
        }
        let status = status_of(&kind)?;
        Ok(match op {
            "GetGatewayResponse" => OpOutput::json(current(&doc, &kind, status)),
            "PutGatewayResponse" => {
                let r = gateway_response(&kind, &input.body)?;
                doc["gatewayResponses"][&kind] = r.clone();
                self.save(ctx, &doc);
                OpOutput::json_status(201, r)
            }
            "UpdateGatewayResponse" => {
                let mut r = current(&doc, &kind, status);
                patch::apply(
                    &mut r,
                    &input.body,
                    &[
                        ("statusCode", "statusCode", Kind::Text),
                        ("responseParameters", "responseParameters", Kind::Map(false)),
                        ("responseTemplates", "responseTemplates", Kind::Map(false)),
                    ],
                )?;
                let r = gateway_response(&kind, &r)?;
                doc["gatewayResponses"][&kind] = r.clone();
                self.save(ctx, &doc);
                OpOutput::json(r)
            }
            _ => {
                let removed = doc["gatewayResponses"]
                    .as_object_mut()
                    .and_then(|o| o.remove(&kind));
                if removed.is_none() {
                    return Err(not_found("GatewayResponse", &kind));
                }
                self.save(ctx, &doc);
                OpOutput::empty(202)
            }
        })
    }

    pub(crate) fn certificate_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (account, region) = scope(ctx);
        let id = input.param("clientCertificateId").unwrap_or_default();
        let key = |id: &str| format!("{account}/{region}/{id}");
        let sb = &ctx.sandbox;
        let existing = || {
            self.host
                .state
                .get(CERTIFICATES_NS, sb, &key(id))
                .ok_or_else(|| not_found("Client Certificate", id))
        };
        Ok(match op {
            "GenerateClientCertificate" => {
                let pem = rcgen::generate_simple_self_signed(vec!["ApiGateway".to_string()])
                    .map_err(|e| CloudError::internal(e.to_string()))?
                    .cert
                    .pem();
                let id = self.id(6);
                let now = self.now();
                let mut c = json!({
                    "clientCertificateId": id,
                    "pemEncodedCertificate": pem,
                    "createdDate": now,
                    "expirationDate": now + 365 * 86_400,
                });
                for k in ["description", "tags"] {
                    if let Some(v) = input.body.get(k) {
                        c[k] = v.clone();
                    }
                }
                self.host
                    .state
                    .put(CERTIFICATES_NS, sb, &key(&id), c.clone());
                OpOutput::json_status(201, c)
            }
            "GetClientCertificate" => OpOutput::json(existing()?),
            "GetClientCertificates" => items(
                self.host
                    .state
                    .list(CERTIFICATES_NS, sb, &key(""))
                    .into_iter()
                    .map(|(_, c)| c)
                    .collect(),
            ),
            "UpdateClientCertificate" => {
                let mut c = existing()?;
                patch::apply(
                    &mut c,
                    &input.body,
                    &[("description", "description", Kind::Text)],
                )?;
                self.host
                    .state
                    .put(CERTIFICATES_NS, sb, &key(id), c.clone());
                OpOutput::json(c)
            }
            _ => {
                existing()?;
                self.host.state.delete(CERTIFICATES_NS, sb, &key(id));
                OpOutput::empty(202)
            }
        })
    }

    pub(crate) fn account_settings(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (account, region) = scope(ctx);
        let key = format!("{account}/{region}");
        let mut settings = self
            .host
            .state
            .get(ACCOUNT_NS, &ctx.sandbox, &key)
            .unwrap_or_else(|| {
                json!({
                    "throttleSettings": {"burstLimit": 5000, "rateLimit": 10000.0},
                    "features": ["UsagePlans"],
                    "apiKeyVersion": "4",
                })
            });
        if op == "UpdateAccount" {
            patch::apply(
                &mut settings,
                &input.body,
                &[("cloudwatchRoleArn", "cloudwatchRoleArn", Kind::Text)],
            )?;
            self.host
                .state
                .put(ACCOUNT_NS, &ctx.sandbox, &key, settings.clone());
        }
        Ok(OpOutput::json(settings))
    }

    pub(crate) fn usage(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (account, region) = scope(ctx);
        let plan_id = input.param("usagePlanId").unwrap_or_default();
        let plan = self
            .host
            .state
            .get(
                PLANS_NS,
                &ctx.sandbox,
                &format!("{account}/{region}/{plan_id}"),
            )
            .ok_or_else(|| not_found("Usage Plan", plan_id))?;
        let date = |k: &str| {
            let format = time::macros::format_description!("[year]-[month]-[day]");
            input
                .query(k)
                .and_then(|d| time::Date::parse(d, format).ok())
                .ok_or_else(|| bad_request(format!("{k} must be a date, YYYY-MM-DD")))
        };
        let (start, end) = (date("startDate")?, date("endDate")?);
        if end < start || (end - start).whole_days() >= 90 {
            return Err(bad_request("The usage period must be 1 to 90 days"));
        }
        let wanted = input.query("keyId");
        let mut used = Map::new();
        for key in plan["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if wanted.is_some_and(|w| w != key) {
                continue;
            }
            let mut days = Vec::new();
            let mut day = start;
            while day <= end {
                let count = self
                    .host
                    .state
                    .get(
                        USAGE_NS,
                        &ctx.sandbox,
                        &format!("{account}/{region}/{plan_id}/{key}/{day}"),
                    )
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                // No plan has a quota, so nothing remains to count down.
                days.push(json!([count, 0]));
                day = day
                    .next_day()
                    .ok_or_else(|| bad_request("Invalid period"))?;
            }
            used.insert(key.to_string(), json!(days));
        }
        Ok(OpOutput::json(json!({
            "usagePlanId": plan_id,
            "startDate": input.query("startDate"),
            "endDate": input.query("endDate"),
            "values": used,
        })))
    }

    pub(crate) fn import_keys(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if input.query("format") != Some("csv") {
            return Err(bad_request("format must be csv"));
        }
        let text = std::str::from_utf8(&input.raw).map_err(|_| bad_request("Not UTF-8"))?;
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let header: Vec<String> = csv_line(lines.next().unwrap_or_default())
            .iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .collect();
        let column = |name: &str| header.iter().position(|h| h == name);
        let (Some(name), Some(value)) = (column("name"), column("key")) else {
            return Err(bad_request("The file needs name and key columns"));
        };
        let (account, region) = scope(ctx);
        let prefix = format!("{account}/{region}/");
        let sb = &ctx.sandbox;
        let existing = self.host.state.list(KEYS_NS, sb, &prefix);
        let mut keys = Vec::new();
        // Every line is checked before any key is made.
        for line in lines {
            let fields = csv_line(line);
            let field = |i: Option<usize>| i.and_then(|i| fields.get(i)).map_or("", |f| f.trim());
            let (n, v) = (field(Some(name)), field(Some(value)));
            if n.is_empty() || !(20..=128).contains(&v.len()) {
                return Err(bad_request(
                    "Each key needs a name and a value of 20 to 128 characters",
                ));
            }
            if existing.iter().any(|(_, k)| k["value"] == v)
                || keys.iter().any(|(k, _): &(Value, String)| k["value"] == v)
            {
                return Err(conflict("API Key already exists"));
            }
            let plans = field(column("usageplanids")).to_string();
            for plan in plans.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                if self
                    .host
                    .state
                    .get(PLANS_NS, sb, &format!("{prefix}{plan}"))
                    .is_none()
                {
                    return Err(not_found("Usage Plan", plan));
                }
            }
            let now = self.now();
            let key = json!({
                "id": self.id(10), "name": n, "value": v,
                "description": field(column("description")),
                "enabled": field(column("enabled")).eq_ignore_ascii_case("true"),
                "createdDate": now, "lastUpdatedDate": now,
            });
            keys.push((key, plans));
        }
        let mut ids = Vec::new();
        for (key, plans) in keys {
            let id = key["id"].as_str().unwrap_or_default().to_string();
            self.host
                .state
                .put(KEYS_NS, sb, &format!("{prefix}{id}"), key);
            for plan in plans.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                let at = format!("{prefix}{plan}");
                if let Some(mut p) = self.host.state.get(PLANS_NS, sb, &at) {
                    let mut members = p["keys"].as_array().cloned().unwrap_or_default();
                    members.push(json!(id));
                    p["keys"] = json!(members);
                    self.host.state.put(PLANS_NS, sb, &at, p);
                }
            }
            ids.push(id);
        }
        Ok(OpOutput::json_status(
            201,
            json!({"ids": ids, "warnings": []}),
        ))
    }

    /// Runs a method as it is configured now, without deploying it and without its
    /// authorization or API key.
    pub(crate) async fn test_invoke(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let api = input.param("restApiId").unwrap_or_default().to_string();
        let rid = input.param("resourceId").unwrap_or_default().to_string();
        let http = input
            .param("httpMethod")
            .unwrap_or_default()
            .to_ascii_uppercase();
        let b = &input.body;
        let temporary = format!("test-invoke-{}", self.id(8));
        let path = {
            let _guard = self.lock();
            let mut doc = self.load(ctx, &api)?;
            let mut resource = doc["resources"]
                .get(&rid)
                .cloned()
                .ok_or_else(|| not_found("Resource", &rid))?;
            let path = resource["path"].as_str().unwrap_or("/").to_string();
            let key = [http.as_str(), "ANY"]
                .into_iter()
                .find(|k| resource["resourceMethods"].get(k).is_some())
                .ok_or_else(|| not_found("Method", &http))?;
            let mut method = resource["resourceMethods"][key].clone();
            if !method["methodIntegration"].is_object() {
                return Err(not_found("Integration", &http));
            }
            method["authorizationType"] = json!("NONE");
            method["apiKeyRequired"] = json!(false);
            resource["resourceMethods"] = json!({ key: method });
            let mut resources = json!({ &rid: resource });
            models::resolve(&doc, &mut resources)?;
            doc["deployments"][&temporary] = json!({"config": {
                "resources": resources, "gatewayResponses": doc["gatewayResponses"],
            }});
            doc["stages"][&temporary] =
                json!({"deploymentId": temporary, "variables": b["stageVariables"]});
            self.save(ctx, &doc);
            path
        };
        let given = b["pathWithQueryString"].as_str().unwrap_or(&path);
        let (given, query) = given.split_once('?').unwrap_or((given, ""));
        let (account, region) = scope(ctx);
        let mut headers: Vec<(String, String)> = b["headers"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
            .collect();
        for (k, all) in b["multiValueHeaders"].as_object().into_iter().flatten() {
            headers.retain(|(name, _)| name != k);
            for v in all
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                headers.push((k.clone(), v.to_string()));
            }
        }
        let call = InternalCall {
            cloud: CloudId::AWS,
            target: CallTarget::Rest {
                method: http.clone(),
                path: format!(
                    "{}{api}.execute-api.{region}.amazonaws.com/{temporary}/{}",
                    apigw::PREFIX,
                    given.trim_start_matches('/')
                ),
            },
            sandbox: ctx.sandbox.clone(),
            principal: Principal {
                cloud: Some(CloudId::AWS),
                id: "apigateway.amazonaws.com".into(),
                kind: "service".into(),
                access_key: None,
                account: Some(account.clone()),
                region: Some(region.clone()),
                claims: json!({ "service": "apigateway" }),
            },
            scope: ctx.scope.clone(),
            query: query
                .split('&')
                .filter(|p| !p.is_empty())
                .map(|p| {
                    let (k, v) = p.split_once('=').unwrap_or((p, ""));
                    (
                        mcle_sdk::util::percent_decode(k),
                        mcle_sdk::util::percent_decode(v),
                    )
                })
                .collect(),
            headers,
            body: Value::Null,
            raw: b["body"].as_str().unwrap_or_default().to_string().into(),
            origin: targets::resource_id(&format!("arn:aws:apigateway:{region}::/restapis/{api}")),
            depth: 1,
        };
        let started = self.host.clock.now();
        let answer = match self.host.invoker() {
            Ok(invoker) => invoker.call(call).await,
            Err(e) => Err(e),
        };
        let latency = (self.host.clock.now() - started)
            .whole_milliseconds()
            .max(0) as u64;
        {
            let _guard = self.lock();
            let mut doc = self.load(ctx, &api)?;
            for k in ["deployments", "stages"] {
                if let Some(o) = doc[k].as_object_mut() {
                    o.remove(&temporary);
                }
            }
            self.save(ctx, &doc);
        }
        let answer = answer?;
        let body = String::from_utf8_lossy(&targets::response_bytes(&answer)).into_owned();
        let mut single = Map::new();
        let mut multi: Map<String, Value> = Map::new();
        for (k, v) in &answer.headers {
            single.insert(k.clone(), json!(v));
            if let Some(a) = multi
                .entry(k.clone())
                .or_insert_with(|| json!([]))
                .as_array_mut()
            {
                a.push(json!(v));
            }
        }
        let log = format!(
            "Execution log for {http} {path}\nMethod completed with status: {}\n",
            answer.status
        );
        Ok(OpOutput::json(json!({
            "status": answer.status, "body": body, "headers": single,
            "multiValueHeaders": multi, "log": log, "latency": latency,
        })))
    }
}
