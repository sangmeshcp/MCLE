//! What the API Gateway control planes, its data plane and IAM share: the stored API documents,
//! invoke hosts, route matching and the permission a function must grant API Gateway.
//!
//! Each API is one document in [`NS`], keyed `{account}/{region}/{apiId}`, holding the API's
//! own wire fields plus `routes`, `integrations`, `authorizers`, `stages` and `deployments`.

use crate::authz::evaluate_documents;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::io::RequestHead;
use mcle_sdk::util::percent_decode;
use mcle_sdk::{Decision, Host, SandboxId};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub const NS: &str = "apigw";
/// API keys and usage plans of REST APIs, keyed `{account}/{region}/{id}`.
pub const KEYS_NS: &str = "apigw-keys";
pub const PLANS_NS: &str = "apigw-plans";
/// Requests counted per usage plan, key and day.
pub const USAGE_NS: &str = "apigw-usage";
/// Manifest name of the facade serving invoke URLs.
pub const DATA_SERVICE: &str = "executeapi";
/// Query parameters [`management_head`] adds, naming the API and stage a management request
/// was sent to.
pub const API_PARAM: &str = "mcle-api-id";
pub const STAGE_PARAM: &str = "mcle-stage";
/// Path prefix the adapter moves an invoke host under.
pub const PREFIX: &str = "/_aws-exec/";
pub const INTERNAL_ERROR: &str = r#"{"message":"Internal Server Error"}"#;

/// The host (lower case, without port) when it is an invoke URL:
/// `<api>.execute-api.<region>.amazonaws.com` or `<api>.execute-api.localhost`,
/// or LocalStack's name for the latter.
pub fn api_host(host: &str) -> Option<String> {
    let name = host
        .rsplit_once(':')
        .filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit()))
        .map_or(host, |(n, _)| n)
        .to_ascii_lowercase();
    let (id, rest) = name.split_once(".execute-api.")?;
    let ours = rest == "localhost"
        || rest.ends_with(".localhost")
        || rest.ends_with(".amazonaws.com")
        || format!(".{rest}").ends_with(crate::LOCALSTACK_HOST);
    (ours && !id.is_empty() && !id.contains('.')).then_some(name)
}

/// The URL a client reaches an API at: the `.localhost` host when MCLE is on loopback,
/// otherwise the path form under the public base URL, which needs no DNS.
pub fn invoke_endpoint(public_base: &str, scheme: &str, api_id: &str, region: &str) -> String {
    let base = public_base.trim_end_matches('/');
    let (http, rest) = base.split_once("://").unwrap_or(("http", base));
    let authority = rest.split('/').next().unwrap_or(rest);
    let (name, port) = match authority.rsplit_once(':') {
        Some((n, p)) if p.bytes().all(|b| b.is_ascii_digit()) => (n, format!(":{p}")),
        _ => (authority, String::new()),
    };
    if matches!(name, "localhost" | "127.0.0.1" | "[::1]" | "0.0.0.0") {
        let s = if scheme.is_empty() { http } else { scheme };
        format!("{s}://{api_id}.execute-api.localhost{port}")
    } else {
        format!("{base}{PREFIX}{api_id}.execute-api.{region}.amazonaws.com")
    }
}

/// `(account, region, document)` of the API with this id.
pub fn find_api(host: &Host, sb: &SandboxId, api_id: &str) -> Option<(String, String, Value)> {
    host.state.list(NS, sb, "").into_iter().find_map(|(k, v)| {
        let mut p = k.split('/');
        let (account, region, id) = (p.next()?, p.next()?, p.next()?);
        (id == api_id).then(|| (account.to_string(), region.to_string(), v))
    })
}

/// Replaces `${stageVariables.name}` references.
pub fn substitute(s: &str, vars: &Value) -> String {
    let mut out = s.to_string();
    if let Some(o) = vars.as_object() {
        for (k, v) in o {
            out = out.replace(
                &format!("${{stageVariables.{k}}}"),
                v.as_str().unwrap_or_default(),
            );
        }
    }
    out
}

/// Whether a mapping template is plain text, using none of VTL's `$` references or `#`
/// directives. Only such templates are honoured.
pub fn literal_template(s: &str) -> bool {
    !s.contains(['$', '#'])
}

/// The function a Lambda integration or authorizer URI names: a function ARN, or the
/// `.../functions/<arn>/invocations` form of an invoke ARN.
pub fn lambda_arn(uri: &str) -> Option<String> {
    let arn = match uri.split_once("/functions/") {
        Some((_, rest)) => rest.strip_suffix("/invocations")?,
        None => uri,
    };
    (arn.starts_with("arn:") && arn.contains(":lambda:") && arn.contains(":function:"))
        .then(|| arn.to_string())
}

/// A request matched against an API.
pub struct Matched {
    pub account: String,
    pub region: String,
    pub api_id: String,
    pub api: Value,
    pub stage_name: String,
    pub stage: Value,
    /// Path below the stage, always starting with `/`.
    pub path: String,
    pub route_key: String,
    /// The route's path template, empty for `$default`.
    pub route_path: String,
    pub route: Value,
    pub integration: Value,
    pub authorizer: Option<Value>,
    pub params: Map<String, Value>,
}

impl Matched {
    pub fn stage_variables(&self) -> &Value {
        &self.stage["stageVariables"]
    }

    pub fn arn(&self) -> String {
        format!(
            "arn:aws:execute-api:{}:{}:{}",
            self.region, self.account, self.api_id
        )
    }

    pub fn websocket(&self) -> bool {
        is_websocket(&self.api)
    }

    /// The ARN of a WebSocket route, as authorizers receive it.
    pub fn route_arn(&self) -> String {
        format!("{}/{}/{}", self.arn(), self.stage_name, self.route_key)
    }

    /// The ARN of this request's method, as authorizers receive it.
    pub fn method_arn(&self, method: &str) -> String {
        format!("{}/{}/{method}{}", self.arn(), self.stage_name, self.path)
    }

    /// The `(function ARN, source ARN)` pairs this request would invoke.
    pub fn functions(&self, method: &str) -> Vec<(String, String)> {
        let mut out = vec![];
        let resource = if self.websocket() {
            format!("/{}", self.route_key)
        } else if self.route_path.is_empty() {
            "/$default".to_string()
        } else {
            format!("/{method}{}", self.route_path)
        };
        if let Some(a) = &self.authorizer {
            if a["authorizerType"] == "REQUEST" {
                if let Some(f) = self.lambda(&a["authorizerUri"]) {
                    let id = a["authorizerId"].as_str().unwrap_or_default();
                    out.push((f, format!("{}/authorizers/{id}", self.arn())));
                }
            }
        }
        if self.integration["integrationType"] == "AWS_PROXY" {
            if let Some(f) = self.lambda(&self.integration["integrationUri"]) {
                out.push((f, format!("{}/{}{resource}", self.arn(), self.stage_name)));
            }
        }
        out
    }

    pub fn lambda(&self, uri: &Value) -> Option<String> {
        lambda_arn(&substitute(uri.as_str()?, self.stage_variables()))
    }
}

/// Specificity of a route path against request segments: exact routes first, then routes with
/// path parameters, then greedy ones; ties go to the one with more literal segments.
/// `(class, literal segments, per-segment rank)`, larger is more specific.
type Specificity = (u8, usize, Vec<u8>);

fn score(template: &str, path: &[&str]) -> Option<(Specificity, Map<String, Value>)> {
    let t: Vec<&str> = template.split('/').filter(|s| !s.is_empty()).collect();
    let mut params = Map::new();
    let mut ranks = vec![];
    let mut literals = 0;
    for (i, seg) in t.iter().enumerate() {
        match seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            Some(name) => {
                if let Some(name) = name.strip_suffix('+') {
                    let rest = path.get(i..).filter(|r| !r.is_empty())?;
                    params.insert(name.to_string(), json!(rest.join("/")));
                    ranks.push(0);
                    return Some(((1, literals, ranks), params));
                }
                params.insert(name.to_string(), json!(path.get(i)?));
                ranks.push(1);
            }
            None => {
                if path.get(i) != Some(seg) {
                    return None;
                }
                literals += 1;
                ranks.push(2);
            }
        }
    }
    if t.len() != path.len() {
        return None;
    }
    let class = if params.is_empty() { 3 } else { 2 };
    Some(((class, literals, ranks), params))
}

/// The route key serving `method path`, its path template and parameters. A named method
/// beats `ANY` on the same path; `$default` serves what nothing else does.
pub fn match_route<'a>(
    keys: impl Iterator<Item = &'a str>,
    method: &str,
    path: &str,
) -> Option<(&'a str, &'a str, Map<String, Value>)> {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    type Hit<'k> = (
        ((u8, usize, Vec<u8>), bool),
        &'k str,
        &'k str,
        Map<String, Value>,
    );
    let mut best: Option<Hit> = None;
    let mut default = None;
    for key in keys {
        if key == "$default" {
            default = Some(key);
            continue;
        }
        let Some((m, template)) = key.split_once(' ') else {
            continue;
        };
        if m != method && m != "ANY" {
            continue;
        }
        if let Some((s, params)) = score(template, &segs) {
            let s = (s, m == method);
            if best.as_ref().is_none_or(|(b, ..)| s > *b) {
                best = Some((s, key, template, params));
            }
        }
    }
    best.map(|(_, k, t, p)| (k, t, p))
        .or(default.map(|k| (k, "", Map::new())))
}

/// Resolves a request on an HTTP API to its stage, route and integration. A stage serves the
/// configuration of its deployment, or the live one when it deploys automatically.
pub fn resolve_http(
    account: &str,
    region: &str,
    api_id: &str,
    doc: &Value,
    method: &str,
    path: &str,
) -> Option<Matched> {
    let stages = doc["stages"].as_object()?;
    let trimmed = path.trim_start_matches('/');
    let (first, rest) = trimmed.split_once('/').unwrap_or((trimmed, ""));
    let (stage_name, stage, path) = match stages.get(first).filter(|_| first != "$default") {
        Some(s) => (first, s, format!("/{rest}")),
        None => ("$default", stages.get("$default")?, path.to_string()),
    };
    let config = if stage["autoDeploy"] == true {
        doc
    } else {
        doc["deployments"]
            .get(stage["deploymentId"].as_str()?)?
            .get("config")?
    };
    let routes: BTreeMap<&str, &Value> = config["routes"]
        .as_object()?
        .values()
        .filter_map(|r| Some((r["routeKey"].as_str()?, r)))
        .collect();
    let (route_key, route_path, params) = match_route(routes.keys().copied(), method, &path)?;
    let route = routes[route_key];
    let integration = route["target"]
        .as_str()
        .and_then(|t| t.strip_prefix("integrations/"))
        .and_then(|i| config["integrations"].get(i))
        .cloned()
        .unwrap_or(Value::Null);
    let authorizer = route["authorizerId"]
        .as_str()
        .and_then(|a| config["authorizers"].get(a))
        .cloned();
    Some(Matched {
        account: account.to_string(),
        region: region.to_string(),
        api_id: api_id.to_string(),
        api: doc["api"].clone(),
        stage_name: stage_name.to_string(),
        stage: stage.clone(),
        path,
        route_key: route_key.to_string(),
        route_path: route_path.to_string(),
        route: route.clone(),
        integration,
        authorizer,
        params,
    })
}

/// Resolves a request on a REST API: the first segment names the stage, the rest a resource.
/// `Err` carries whether the stage exists, which decides what the caller is told.
pub fn resolve_rest(
    account: &str,
    region: &str,
    api_id: &str,
    doc: &Value,
    method: &str,
    path: &str,
) -> Result<Matched, bool> {
    let trimmed = path.trim_start_matches('/');
    let (stage_name, rest) = trimmed.split_once('/').unwrap_or((trimmed, ""));
    let stage = doc["stages"].get(stage_name).ok_or(false)?;
    let config = stage["deploymentId"]
        .as_str()
        .and_then(|d| doc["deployments"].get(d))
        .and_then(|d| d.get("config"))
        .ok_or(false)?;
    let path = format!("/{rest}");
    let mut methods: BTreeMap<String, (&str, &Value)> = BTreeMap::new();
    for r in config["resources"].as_object().into_iter().flatten() {
        let template = r.1["path"].as_str().unwrap_or_default();
        for (m, v) in r.1["resourceMethods"].as_object().into_iter().flatten() {
            methods.insert(format!("{m} {template}"), (template, v));
        }
    }
    let (route_key, _, params) =
        match_route(methods.keys().map(String::as_str), method, &path).ok_or(true)?;
    let (template, found) = methods[route_key];
    let integration = &found["methodIntegration"];
    let authorizer = found["authorizerId"]
        .as_str()
        .filter(|_| found["authorizationType"] == "CUSTOM")
        .and_then(|a| config["authorizers"].get(a))
        .map(|a| {
            json!({
                "authorizerType": "REQUEST", "authorizerId": a["id"],
                "authorizerUri": a["authorizerUri"], "type": a["type"],
                "identitySource": a["identitySource"],
            })
        });
    Ok(Matched {
        account: account.to_string(),
        region: region.to_string(),
        api_id: api_id.to_string(),
        api: doc["api"].clone(),
        stage_name: stage_name.to_string(),
        stage: json!({"stageVariables": stage["variables"]}),
        path,
        route_key: route_key.to_string(),
        route_path: template.to_string(),
        route: found.clone(),
        integration: json!({
            "integrationType": integration["type"], "integrationUri": integration["uri"],
        }),
        authorizer,
        params,
    })
}

/// Whether this is the `api` member of a WebSocket API.
pub fn is_websocket(api: &Value) -> bool {
    api["protocolType"] == "WEBSOCKET"
}

/// A route of a WebSocket API's deployed stage, with its integration and authorizer. Without a
/// route of that key only `route` and `integration` are null. `None` when the stage does not
/// exist or has nothing deployed.
pub fn websocket_match(
    account: &str,
    region: &str,
    api_id: &str,
    doc: &Value,
    stage_name: &str,
    route_key: &str,
) -> Option<Matched> {
    let stage = doc["stages"].get(stage_name)?;
    let config = doc["deployments"]
        .get(stage["deploymentId"].as_str()?)?
        .get("config")?;
    let route = config["routes"]
        .as_object()?
        .values()
        .find(|r| r["routeKey"] == route_key)
        .cloned()
        .unwrap_or(Value::Null);
    let integration = route["target"]
        .as_str()
        .and_then(|t| t.strip_prefix("integrations/"))
        .and_then(|i| config["integrations"].get(i))
        .cloned()
        .unwrap_or(Value::Null);
    let authorizer = route["authorizerId"]
        .as_str()
        .filter(|_| route["authorizationType"] == "CUSTOM")
        .and_then(|a| config["authorizers"].get(a))
        .cloned();
    Some(Matched {
        account: account.to_string(),
        region: region.to_string(),
        api_id: api_id.to_string(),
        api: doc["api"].clone(),
        stage_name: stage_name.to_string(),
        stage: stage.clone(),
        path: String::new(),
        route_key: route_key.to_string(),
        route_path: String::new(),
        route,
        integration,
        authorizer,
        params: Map::new(),
    })
}

/// The route of the WebSocket API that a data-plane resource (`"GET host /stage"` for
/// `$connect`, `"POST host /stage/routeKey"` for another route) addresses.
fn websocket_route(host: &Host, sb: &SandboxId, resource: &str) -> Option<Matched> {
    let mut p = resource.splitn(3, ' ');
    let (_, api_host, path) = (p.next()?, p.next()?, p.next()?);
    let api_id = api_host.split('.').next()?;
    let (account, region, doc) = find_api(host, sb, api_id)?;
    if !is_websocket(&doc["api"]) {
        return None;
    }
    let path = path.trim_start_matches('/');
    let (stage, route_key) = match path.split_once('/') {
        Some((stage, key)) if !key.trim_matches('/').is_empty() => (stage, key),
        _ => (path.trim_end_matches('/'), "$connect"),
    };
    websocket_match(&account, &region, api_id, &doc, stage, route_key)
}

/// The account and ARN a caller needs `execute-api:Invoke` on to open this connection, when
/// the API's `$connect` route uses `AWS_IAM` authorization.
pub fn iam_connect(host: &Host, sb: &SandboxId, resource: &str) -> Option<(String, String)> {
    let m = websocket_route(host, sb, resource).filter(|m| m.route_key == "$connect")?;
    (m.route["authorizationType"] == "AWS_IAM").then(|| (m.account.clone(), m.route_arn()))
}

/// Turns `.../<api host>/<stage>/@connections/<id>` into the management API's own path, naming
/// the API and stage in the query. Drops any such parameter the client sent.
pub fn management_head(mut head: RequestHead, signed_for: Option<&str>) -> RequestHead {
    let id_of = |rest: &str| {
        let parts: Vec<&str> = rest.split('/').collect();
        let [api_host, stage, "@connections" | "%40connections", id] = parts.as_slice() else {
            return None;
        };
        let name = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        };
        let api = api_host.split('.').next()?;
        (name(api) && name(stage) && !id.is_empty())
            .then(|| (api.to_string(), stage.to_string(), id.to_string()))
    };
    let managed = head.path.starts_with("/@connections/");
    let invoked = head
        .path
        .strip_prefix(PREFIX)
        .filter(|_| signed_for == Some("execute-api"))
        .and_then(id_of);
    if !managed && invoked.is_none() {
        return head;
    }
    let mut query: Vec<String> = head
        .query
        .split('&')
        .filter(|kv| {
            let name = percent_decode(kv.split('=').next().unwrap_or_default());
            !kv.is_empty() && name != API_PARAM && name != STAGE_PARAM
        })
        .map(str::to_string)
        .collect();
    if let Some((api, stage, id)) = invoked {
        head.path = format!("/@connections/{id}");
        query.insert(0, format!("{STAGE_PARAM}={stage}"));
        query.insert(0, format!("{API_PARAM}={api}"));
    }
    head.query = query.join("&");
    head
}

/// Whether the resource policy of the function lets `apigateway.amazonaws.com` invoke it from
/// `source_arn`. A function that does not exist is left to the integration to report.
fn permits(crud: &CrudEngine, sb: &SandboxId, arn: &str, source_arn: &str) -> Option<String> {
    let account = arn.split(':').nth(4).unwrap_or_default();
    // Qualified ARNs (`function:name:alias`) are stored on the unqualified function.
    let base: Vec<&str> = arn.split(':').take(7).collect();
    let base = base.join(":");
    let rec = crud
        .list(sb, "function", "")
        .into_iter()
        .find(|r| r.body["FunctionArn"].as_str() == Some(base.as_str()))?;
    let statements: Vec<Value> = rec.body["_policy"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|s| {
                    let p = &s["Principal"];
                    p == "*" || p["Service"] == "apigateway.amazonaws.com"
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let ctx: BTreeMap<String, String> = [
        ("AWS:SourceArn".to_string(), source_arn.to_string()),
        ("AWS:SourceAccount".to_string(), account.to_string()),
    ]
    .into();
    let doc = json!({ "Statement": statements });
    match evaluate_documents(
        &[(format!("{arn}#policy"), doc)],
        "lambda:InvokeFunction",
        Some(arn),
        &ctx,
    ) {
        Decision::Allow { .. } => None,
        Decision::Deny { .. } => Some(format!(
            "the resource policy of {arn} does not allow apigateway.amazonaws.com to invoke it from {source_arn}"
        )),
    }
}

/// The IAM decision for a data-plane request, whose resource is `"METHOD host /path"`.
pub fn invoke_permission(
    host: &Host,
    crud: &CrudEngine,
    sb: &SandboxId,
    resource: &str,
) -> Decision {
    let allow = Decision::Allow { matched: vec![] };
    let mut p = resource.splitn(3, ' ');
    let (Some(method), Some(api_host), Some(path)) = (p.next(), p.next(), p.next()) else {
        return allow;
    };
    let api_id = api_host.split('.').next().unwrap_or_default();
    let Some((account, region, doc)) = find_api(host, sb, api_id) else {
        return allow;
    };
    let matched = if is_websocket(&doc["api"]) {
        websocket_route(host, sb, resource)
    } else {
        resolve(&account, &region, api_id, &doc, method, path)
    };
    let Some(m) = matched else {
        return allow;
    };
    for (arn, source) in m.functions(method) {
        if let Some(reason) = permits(crud, sb, &arn, &source) {
            return Decision::Deny {
                reason,
                matched: vec![],
            };
        }
    }
    allow
}

/// Resolves a request on any API this module knows.
pub fn resolve(
    account: &str,
    region: &str,
    api_id: &str,
    doc: &Value,
    method: &str,
    path: &str,
) -> Option<Matched> {
    if doc["kind"] == "REST" {
        resolve_rest(account, region, api_id, doc, method, path).ok()
    } else {
        resolve_http(account, region, api_id, doc, method, path)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_deny_in_the_resource_policy_wins() {
        let host = mcle_core::build_host(&Default::default()).unwrap();
        let crud = CrudEngine::new(&host);
        let sb = SandboxId("default".into());
        let arn = "arn:aws:lambda:us-east-1:000000000000:function:f";
        let source = "arn:aws:execute-api:us-east-1:000000000000:api/prod/$default";
        let allow = json!({"Effect": "Allow", "Principal": {"Service": "apigateway.amazonaws.com"},
                           "Action": "lambda:InvokeFunction", "Resource": arn});
        let mut deny = allow.clone();
        deny["Effect"] = json!("Deny");
        deny["Condition"] = json!({"ArnLike": {"AWS:SourceArn": source}});
        let target = mcle_sdk::crud::CrudTarget {
            name: "f".into(),
            id: "f".into(),
            parent: String::new(),
        };
        let body = json!({"FunctionArn": arn, "_policy": [allow, deny]});
        crud.create(&sb, "function", &target, body).unwrap();
        assert!(permits(&crud, &sb, arn, source).is_some());
        let sibling = source.replace("$default", "other");
        assert!(permits(&crud, &sb, arn, &sibling).is_none());
    }

    #[test]
    fn hosts() {
        assert_eq!(
            api_host("Abc123.execute-api.us-east-1.amazonaws.com:443").as_deref(),
            Some("abc123.execute-api.us-east-1.amazonaws.com")
        );
        assert!(api_host("abc.execute-api.localhost:4700").is_some());
        assert!(api_host("abc.execute-api.localhost.localstack.cloud:4566").is_some());
        assert!(api_host("execute-api.us-east-1.amazonaws.com").is_none());
        assert!(api_host("abc.execute-api.example.com").is_none());
        assert!(api_host("apigateway.us-east-1.amazonaws.com").is_none());
    }

    #[test]
    fn management_paths() {
        let head = |path: &str, query: &str| RequestHead {
            path: path.into(),
            query: query.into(),
            ..Default::default()
        };
        let sent = head(
            "/_aws-exec/a1.execute-api.localhost/prod/@connections/x%3D",
            "mcle-api-id=evil&a=1&mcle%2Dstage=evil",
        );
        let got = management_head(sent.clone(), Some("execute-api"));
        assert_eq!(got.path, "/@connections/x%3D");
        assert_eq!(got.query, "mcle-api-id=a1&mcle-stage=prod&a=1");
        assert_eq!(management_head(sent.clone(), None).path, sent.path);
        let direct = management_head(head("/@connections/x", "mcle-api-id=a1"), None);
        assert_eq!(direct.query, "");
        for path in [
            "/_aws-exec/a1.execute-api.localhost/@connections/x",
            "/_aws-exec/a1.execute-api.localhost/a/b/@connections/x",
            "/_aws-exec/a1.execute-api.localhost/a&b/@connections/x",
        ] {
            assert_eq!(
                management_head(head(path, ""), Some("execute-api")).path,
                path
            );
        }
    }

    #[test]
    fn route_priority() {
        let keys = [
            "GET /pets/dog/1",
            "GET /pets/dog/{id}",
            "GET /pets/{proxy+}",
            "ANY /pets/{proxy+}",
            "ANY /{proxy+}",
            "ANY /pets/dog/1",
            "$default",
        ];
        let hit = |m, p| match_route(keys.into_iter(), m, p).map(|h| h.0);
        assert_eq!(hit("GET", "/pets/dog/1"), Some("GET /pets/dog/1"));
        assert_eq!(hit("POST", "/pets/dog/1"), Some("ANY /pets/dog/1"));
        assert_eq!(hit("GET", "/pets/dog/2"), Some("GET /pets/dog/{id}"));
        assert_eq!(hit("GET", "/pets/cat/2"), Some("GET /pets/{proxy+}"));
        assert_eq!(hit("PUT", "/pets/cat/2"), Some("ANY /pets/{proxy+}"));
        assert_eq!(hit("GET", "/owners"), Some("ANY /{proxy+}"));
        assert_eq!(hit("GET", "/"), Some("$default"));
    }

    #[test]
    fn invoke_arns_and_endpoints() {
        let f = "arn:aws:lambda:us-east-1:000000000000:function:f";
        assert_eq!(lambda_arn(f).as_deref(), Some(f));
        let uri = format!(
            "arn:aws:apigateway:us-east-1:lambda:path/2015-03-31/functions/{f}/invocations"
        );
        assert_eq!(lambda_arn(&uri).as_deref(), Some(f));
        assert_eq!(lambda_arn("http://localhost/x"), None);
        assert_eq!(
            invoke_endpoint("http://localhost:4700", "", "a1", "us-east-1"),
            "http://a1.execute-api.localhost:4700"
        );
        assert_eq!(
            invoke_endpoint("http://mcle:4700", "", "a1", "us-east-1"),
            "http://mcle:4700/_aws-exec/a1.execute-api.us-east-1.amazonaws.com"
        );
    }
}
