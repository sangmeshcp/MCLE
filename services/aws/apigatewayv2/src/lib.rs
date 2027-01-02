#![forbid(unsafe_code)]
//! The HTTP API control plane. Each API is one document in the store that
//! `mcle_cloud_aws::apigw` describes, which the invoke URL facade reads.

mod domains;
#[path = "../gen/mod.rs"]
pub mod gen;
mod openapi;
mod rules;
mod validate;

use mcle_cloud_aws::apigw::{self, NS};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, PoisonError};
use time::format_description::well_known::Rfc3339;

pub struct ApiGatewayV2 {
    host: Host,
    /// Serialises read-modify-write of API documents; clients create routes in parallel.
    write: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ApiGatewayV2 {
        host: host.clone(),
        write: Mutex::default(),
    })
}

pub(crate) fn bad_request(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg.into()).with_code("BadRequestException")
}

fn not_found(kind: &str, id: &str) -> CloudError {
    CloudError::not_found(format!("Invalid {kind} identifier specified {id}"))
        .with_code("NotFoundException")
}

fn conflict(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, msg.into()).with_code("ConflictException")
}

/// The sub-resources of an API: operation noun, document member, id member and URL label.
const KINDS: [(&str, &str, &str, &str); 5] = [
    ("Route", "routes", "routeId", "RouteId"),
    (
        "Integration",
        "integrations",
        "integrationId",
        "IntegrationId",
    ),
    ("Stage", "stages", "stageName", "StageName"),
    ("Deployment", "deployments", "deploymentId", "DeploymentId"),
    ("Authorizer", "authorizers", "authorizerId", "AuthorizerId"),
];

/// Wire members of a request body, without the nulls.
fn members(body: &Value) -> Map<String, Value> {
    body.as_object()
        .map(|o| {
            o.iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default()
}

fn list(items: impl Iterator<Item = Value>) -> OpOutput {
    OpOutput::json(json!({ "items": items.collect::<Vec<_>>() }))
}

impl ApiGatewayV2 {
    fn now(&self) -> String {
        self.host
            .clock
            .now()
            .replace_nanosecond(0)
            .ok()
            .and_then(|t| t.format(&Rfc3339).ok())
            .unwrap_or_default()
    }

    fn id(&self, len: usize) -> String {
        self.host.ids.alnum(len).to_ascii_lowercase()
    }

    fn api_view(&self, ctx: &RequestContext, doc: &Value) -> Value {
        let mut api = doc["api"].clone();
        let id = api["apiId"].as_str().unwrap_or_default().to_string();
        let (_, region) = scope(ctx);
        let mut endpoint = apigw::invoke_endpoint(&ctx.public_base_url, "", &id, &region);
        if apigw::is_websocket(&api) {
            // `http` to `ws`, and `https` to `wss`.
            endpoint = endpoint.replacen("http", "ws", 1);
        }
        api["apiEndpoint"] = json!(endpoint);
        api
    }

    fn key(ctx: &RequestContext, api_id: &str) -> String {
        let (account, region) = scope(ctx);
        format!("{account}/{region}/{api_id}")
    }

    fn load(&self, ctx: &RequestContext, api_id: &str) -> Result<Value, CloudError> {
        self.host
            .state
            .get(NS, &ctx.sandbox, &Self::key(ctx, api_id))
            .filter(is_v2)
            .ok_or_else(|| not_found("API", api_id))
    }

    fn save(&self, ctx: &RequestContext, doc: &Value) {
        let id = doc["api"]["apiId"].as_str().unwrap_or_default();
        self.host
            .state
            .put(NS, &ctx.sandbox, &Self::key(ctx, id), doc.clone());
    }

    fn create_api(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut b = members(&input.body);
        let name = b.get("name").and_then(Value::as_str).unwrap_or_default();
        if name.is_empty() {
            return Err(bad_request("Name is required"));
        }
        let quick = (b.remove("target"), b.remove("routeKey"));
        let websocket = apigw::is_websocket(&Value::Object(b.clone()));
        validate::api(&b, websocket)?;
        if websocket {
            if quick.0.is_some() || quick.1.is_some() {
                return Err(bad_request("Quick create is only supported for HTTP APIs"));
            }
            if !b.contains_key("routeSelectionExpression") {
                return Err(bad_request("RouteSelectionExpression is required"));
            }
        }
        let id = self.id(10);
        for (k, v) in [
            ("apiId", json!(id)),
            ("createdDate", json!(self.now())),
            (
                "routeSelectionExpression",
                json!("$request.method $request.path"),
            ),
            (
                "apiKeySelectionExpression",
                json!("$request.header.x-api-key"),
            ),
            ("disableExecuteApiEndpoint", json!(false)),
        ] {
            b.entry(k).or_insert(v);
        }
        let mut doc = json!({
            "api": b, "routes": {}, "integrations": {}, "stages": {},
            "deployments": {}, "authorizers": {},
        });
        // Quick create: one integration, a route to it and an auto-deploying `$default` stage.
        if let Some(target) = quick.0.as_ref().and_then(Value::as_str) {
            let lambda = apigw::lambda_arn(target).is_some();
            let mut i = json!({
                "integrationType": if lambda { "AWS_PROXY" } else { "HTTP_PROXY" },
                "integrationUri": target,
                "integrationMethod": if lambda { "POST" } else { "ANY" },
                "payloadFormatVersion": if lambda { "2.0" } else { "1.0" },
                "connectionType": "INTERNET",
                "timeoutInMillis": 30000,
                "integrationId": self.id(7),
                "apiGatewayManaged": true,
            });
            validate::integration(
                &i.as_object().cloned().unwrap_or_default(),
                &ctx.public_base_url,
                false,
            )?;
            let iid = i["integrationId"].take();
            let iid = iid.as_str().unwrap_or_default().to_string();
            i["integrationId"] = json!(iid);
            let rid = self.id(7);
            let key = quick
                .1
                .as_ref()
                .and_then(Value::as_str)
                .unwrap_or("$default");
            validate::route_key(key, false)?;
            doc["routes"][&rid] = json!({
                "routeId": rid, "routeKey": key, "authorizationType": "NONE",
                "apiKeyRequired": false, "apiGatewayManaged": true,
                "target": format!("integrations/{iid}"),
            });
            doc["integrations"][&iid] = i;
            let now = self.now();
            doc["stages"]["$default"] = json!({
                "stageName": "$default", "autoDeploy": true, "createdDate": now,
                "lastUpdatedDate": now, "apiGatewayManaged": true,
            });
        } else if quick.1.is_some() {
            return Err(bad_request("RouteKey is only valid together with Target"));
        }
        self.save(ctx, &doc);
        Ok(OpOutput::json_status(201, self.api_view(ctx, &doc)))
    }

    /// Creates (`existing` is `None`) or patches one sub-resource of `doc`.
    fn put_child(
        &self,
        ctx: &RequestContext,
        kind: &str,
        doc: &Value,
        existing: Option<Value>,
        body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let creating = existing.is_none();
        let websocket = apigw::is_websocket(&doc["api"]);
        let mut v = existing.unwrap_or_else(|| json!({}));
        let Some(o) = v.as_object_mut() else {
            return Err(CloudError::internal("corrupt API document"));
        };
        let changed = body.clone();
        o.extend(body);
        match kind {
            "Route" => {
                if creating {
                    o.entry("authorizationType").or_insert(json!("NONE"));
                    o.entry("apiKeyRequired").or_insert(json!(false));
                }
                let id = o.get("routeId").cloned().unwrap_or_default();
                validate::route(o, doc)?;
                let key = o["routeKey"].clone();
                let taken = doc["routes"].as_object().is_some_and(|r| {
                    r.values()
                        .any(|r| r["routeKey"] == key && r["routeId"] != id)
                });
                if taken {
                    return Err(conflict(format!(
                        "Route with key {} already exists for this API",
                        key.as_str().unwrap_or_default()
                    )));
                }
                if creating {
                    o.insert("routeId".into(), json!(self.id(7)));
                }
            }
            "Integration" => {
                if creating {
                    let lambda = o["integrationType"] == "AWS_PROXY";
                    o.entry("integrationMethod")
                        .or_insert(json!(if lambda || websocket { "POST" } else { "ANY" }));
                    o.entry("payloadFormatVersion").or_insert(json!("1.0"));
                    o.entry("connectionType").or_insert(json!("INTERNET"));
                    o.entry("timeoutInMillis").or_insert(json!(if websocket {
                        29000
                    } else {
                        30000
                    }));
                    if websocket {
                        o.entry("passthroughBehavior")
                            .or_insert(json!("WHEN_NO_MATCH"));
                    }
                }
                validate::integration(o, &ctx.public_base_url, websocket)?;
                if creating {
                    o.insert("integrationId".into(), json!(self.id(7)));
                }
            }
            "Authorizer" => {
                validate::authorizer(o, websocket)?;
                if creating {
                    o.insert("authorizerId".into(), json!(self.id(6)));
                }
            }
            "Stage" => {
                validate::stage(&changed)?;
                if websocket && o.get("autoDeploy") == Some(&Value::Bool(true)) {
                    return Err(bad_request("Auto deploy is only supported for HTTP APIs"));
                }
                let now = self.now();
                if creating {
                    let name = o
                        .get("stageName")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    validate::stage_name(name)?;
                    if websocket && name == "$default" {
                        return Err(bad_request(
                            "$default stages are only supported for HTTP APIs",
                        ));
                    }
                    if doc["stages"].get(name).is_some() {
                        return Err(conflict("Stage already exists"));
                    }
                    o.insert("createdDate".into(), json!(now));
                    o.entry("autoDeploy").or_insert(json!(false));
                }
                o.insert("lastUpdatedDate".into(), json!(now));
                if let Some(d) = changed.get("deploymentId").and_then(Value::as_str) {
                    if doc["deployments"].get(d).is_none() {
                        return Err(not_found("Deployment", d));
                    }
                }
            }
            "Deployment" if creating => {
                let stage = o.remove("stageName");
                if let Some(s) = stage.as_ref().and_then(Value::as_str) {
                    if doc["stages"].get(s).is_none() {
                        return Err(not_found("Stage", s));
                    }
                }
                if doc["routes"].as_object().is_none_or(Map::is_empty) {
                    return Err(bad_request(
                        "At least one route is required to deploy an API.",
                    ));
                }
                o.insert("deploymentId".into(), json!(self.id(6)));
                o.insert("createdDate".into(), json!(self.now()));
                o.insert("deploymentStatus".into(), json!("DEPLOYED"));
                o.insert("autoDeployed".into(), json!(false));
                o.insert(
                    "config".into(),
                    json!({
                        "routes": doc["routes"], "integrations": doc["integrations"],
                        "authorizers": doc["authorizers"],
                    }),
                );
            }
            _ => {}
        }
        Ok(v)
    }

    fn child(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        verb: &str,
        (kind, member, id_key, label): (&str, &str, &str, &str),
    ) -> Result<OpOutput, CloudError> {
        let api_id = input.param("ApiId").unwrap_or_default();
        let mut doc = self.load(ctx, api_id)?;
        let public = |v: &Value| {
            let mut v = v.clone();
            if let Some(o) = v.as_object_mut() {
                o.remove("config");
                o.remove("routeResponses");
            }
            v
        };
        if verb == "Gets" {
            return Ok(list(
                doc[member]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(_, v)| public(v)),
            ));
        }
        if verb == "Create" {
            let body = members(&input.body);
            let stage = body.get("stageName").cloned();
            let v = self.put_child(ctx, kind, &doc, None, body)?;
            let id = v[id_key].as_str().unwrap_or_default().to_string();
            doc[member][&id] = v.clone();
            // A deployment created for a stage becomes what it serves.
            if let (true, Some(s)) = (kind == "Deployment", stage.as_ref().and_then(Value::as_str))
            {
                doc["stages"][s]["deploymentId"] = json!(id);
                doc["stages"][s]["lastUpdatedDate"] = json!(self.now());
            }
            self.save(ctx, &doc);
            return Ok(OpOutput::json_status(201, public(&v)));
        }
        let id = input.param(label).unwrap_or_default().to_string();
        let existing = doc[member]
            .get(&id)
            .cloned()
            .ok_or_else(|| not_found(kind, &id))?;
        Ok(match verb {
            "Get" => OpOutput::json(public(&existing)),
            "Update" => {
                let mut body = members(&input.body);
                body.remove(id_key);
                let v = self.put_child(ctx, kind, &doc, Some(existing), body)?;
                doc[member][&id] = v.clone();
                self.save(ctx, &doc);
                OpOutput::json(public(&v))
            }
            _ => {
                let used = |m: &str, field: &str, value: &str| {
                    doc[m]
                        .as_object()
                        .is_some_and(|o| o.values().any(|v| v[field] == value))
                };
                let in_use = match kind {
                    "Integration" => used("routes", "target", &format!("integrations/{id}")),
                    "Authorizer" => used("routes", "authorizerId", &id),
                    "Deployment" => used("stages", "deploymentId", &id),
                    _ => false,
                };
                if in_use {
                    return Err(conflict(format!(
                        "Cannot delete {kind} {id} while it is in use"
                    )));
                }
                if let Some(o) = doc[member].as_object_mut() {
                    o.remove(&id);
                }
                self.save(ctx, &doc);
                OpOutput::empty(204)
            }
        })
    }

    /// The responses of one WebSocket route, kept inside the route.
    fn route_response(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let api_id = input.param("ApiId").unwrap_or_default();
        let route_id = input.param("RouteId").unwrap_or_default();
        let id = input.param("RouteResponseId").unwrap_or_default();
        let mut doc = self.load(ctx, api_id)?;
        if !apigw::is_websocket(&doc["api"]) {
            return Err(bad_request(
                "Route responses are only supported for WebSocket APIs",
            ));
        }
        let route = doc["routes"]
            .get_mut(route_id)
            .ok_or_else(|| not_found("Route", route_id))?;
        let existing = route["routeResponses"].get(id).cloned();
        let missing = || not_found("RouteResponse", id);
        let out = match ctx.op.as_str() {
            "GetRouteResponses" => {
                return Ok(list(
                    route["routeResponses"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(_, v)| v.clone()),
                ))
            }
            "GetRouteResponse" => return existing.map(OpOutput::json).ok_or_else(missing),
            "CreateRouteResponse" => {
                let mut body = members(&input.body);
                validate::route_response(&body, true)?;
                if route["routeResponses"]
                    .as_object()
                    .is_some_and(|r| !r.is_empty())
                {
                    return Err(conflict("Route response with key $default already exists"));
                }
                let new = self.id(6);
                body.insert("routeResponseId".into(), json!(new));
                route["routeResponses"][&new] = Value::Object(body.clone());
                OpOutput::json_status(201, Value::Object(body))
            }
            "UpdateRouteResponse" => {
                let mut v = existing.ok_or_else(missing)?;
                let mut body = members(&input.body);
                body.remove("routeResponseId");
                validate::route_response(&body, false)?;
                if let Some(o) = v.as_object_mut() {
                    o.extend(body);
                }
                route["routeResponses"][id] = v.clone();
                OpOutput::json(v)
            }
            _ => {
                existing.ok_or_else(missing)?;
                if let Some(o) = route["routeResponses"].as_object_mut() {
                    o.remove(id);
                }
                OpOutput::empty(204)
            }
        };
        self.save(ctx, &doc);
        Ok(out)
    }

    /// Tags of an API (`.../apis/{id}`) or stage (`.../apis/{id}/stages/{name}`) ARN.
    fn tags(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let arn = input.param("ResourceArn").unwrap_or_default();
        let invalid = || not_found("resource", arn);
        if mcle_cloud_aws::foreign_arn(&ctx.scope, arn) {
            return Err(invalid());
        }
        for (kind, ns) in [
            ("::/domainnames/", mcle_cloud_aws::apigw_domains::DOMAINS_NS),
            ("::/vpclinks/", mcle_cloud_aws::apigw_domains::VPC_LINKS_NS),
        ] {
            if let Some((_, id)) = arn.split_once(kind) {
                let (account, region) = scope(ctx);
                let key = format!("{account}/{region}/{id}");
                let mut v = self
                    .host
                    .state
                    .get(ns, &ctx.sandbox, &key)
                    .ok_or_else(invalid)?;
                let mut tags = v["tags"].as_object().cloned().unwrap_or_default();
                let out = match op {
                    "GetTags" => return Ok(OpOutput::json(json!({ "tags": tags }))),
                    "TagResource" => {
                        tags.extend(members(&input.body["tags"]));
                        OpOutput::json_status(201, json!({}))
                    }
                    _ => {
                        for (k, t) in &input.query {
                            if k == "tagKeys" {
                                tags.remove(t);
                            }
                        }
                        OpOutput::empty(204)
                    }
                };
                v["tags"] = Value::Object(tags);
                self.host.state.put(ns, &ctx.sandbox, &key, v);
                return Ok(out);
            }
        }
        let path = arn.split_once("::/apis/").ok_or_else(invalid)?.1;
        let parts: Vec<&str> = path.split('/').collect();
        let mut doc = self.load(ctx, parts.first().copied().unwrap_or_default())?;
        let target = match parts.as_slice() {
            [_] => &mut doc["api"],
            [_, "stages", s] => doc["stages"].get_mut(*s).ok_or_else(invalid)?,
            _ => return Err(invalid()),
        };
        let mut tags = target["tags"].as_object().cloned().unwrap_or_default();
        let out = match op {
            "GetTags" => return Ok(OpOutput::json(json!({ "tags": tags }))),
            "TagResource" => {
                tags.extend(members(&input.body["tags"]));
                OpOutput::json_status(201, json!({}))
            }
            _ => {
                for (k, v) in &input.query {
                    if k == "tagKeys" {
                        tags.remove(v);
                    }
                }
                OpOutput::empty(204)
            }
        };
        target["tags"] = Value::Object(tags);
        self.save(ctx, &doc);
        Ok(out)
    }

    fn run(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let _guard = self.write.lock().unwrap_or_else(PoisonError::into_inner);
        let op = ctx.op.as_str();
        let api_id = input.param("ApiId").unwrap_or_default();
        Ok(match op {
            "ImportApi" | "ReimportApi" => self.import_op(ctx, input)?,
            "ExportApi" => self.export(ctx, input)?,
            _ if op.contains("RoutingRule") => self.rule_op(ctx, input)?,
            _ if op.contains("ApiMapping") => self.mapping_op(ctx, input)?,
            _ if op.contains("DomainName") => self.domain_op(ctx, input)?,
            _ if op.contains("VpcLink") => self.vpc_link_op(ctx, input)?,
            "CreateApi" => self.create_api(ctx, input)?,
            "GetApi" => OpOutput::json(self.api_view(ctx, &self.load(ctx, api_id)?)),
            "GetApis" => {
                let (account, region) = scope(ctx);
                let prefix = format!("{account}/{region}/");
                list(
                    self.host
                        .state
                        .list(NS, &ctx.sandbox, &prefix)
                        .into_iter()
                        .filter(|(_, d)| is_v2(d))
                        .map(|(_, d)| self.api_view(ctx, &d)),
                )
            }
            "UpdateApi" => {
                let mut doc = self.load(ctx, api_id)?;
                let mut body = members(&input.body);
                for k in ["target", "routeKey", "credentialsArn"] {
                    if body.remove(k).is_some() {
                        return Err(bad_request(format!(
                            "{k} can't be changed by UpdateApi in MCLE; update the route or integration"
                        )));
                    }
                }
                validate::api(&body, apigw::is_websocket(&doc["api"]))?;
                if let Some(o) = doc["api"].as_object_mut() {
                    body.remove("apiId");
                    o.extend(body);
                }
                self.save(ctx, &doc);
                OpOutput::json(self.api_view(ctx, &doc))
            }
            "DeleteApi" => {
                self.load(ctx, api_id)?;
                self.host
                    .state
                    .delete(NS, &ctx.sandbox, &Self::key(ctx, api_id));
                OpOutput::empty(204)
            }
            "CreateRouteResponse"
            | "GetRouteResponse"
            | "GetRouteResponses"
            | "UpdateRouteResponse"
            | "DeleteRouteResponse" => self.route_response(ctx, input)?,
            "DeleteCorsConfiguration" => {
                let mut doc = self.load(ctx, api_id)?;
                if let Some(o) = doc["api"].as_object_mut() {
                    o.remove("corsConfiguration");
                }
                self.save(ctx, &doc);
                OpOutput::empty(204)
            }
            "GetTags" | "TagResource" | "UntagResource" => self.tags(ctx, op, input)?,
            _ => {
                let (verb, noun) = ["Create", "Get", "Update", "Delete"]
                    .into_iter()
                    .find_map(|v| op.strip_prefix(v).map(|n| (v, n)))
                    .ok_or_else(|| CloudError::not_implemented(&ctx.service, op))?;
                let kind = KINDS
                    .into_iter()
                    .find(|k| k.0 == noun || (verb == "Get" && noun.strip_suffix('s') == Some(k.0)))
                    .ok_or_else(|| CloudError::not_implemented(&ctx.service, op))?;
                let verb = if verb == "Get" && noun != kind.0 {
                    "Gets"
                } else {
                    verb
                };
                self.child(ctx, input, verb, kind)?
            }
        })
    }
}

/// REST APIs share the namespace and have no protocol type.
fn is_v2(doc: &Value) -> bool {
    doc["api"]["protocolType"] == "HTTP" || apigw::is_websocket(&doc["api"])
}

fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ApiGatewayV2 {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        _op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        if gen::OPS
            .iter()
            .any(|o| o.name == ctx.op && o.level == mcle_sdk::FidelityLevel::L0)
        {
            return Err(CloudError::not_implemented(&ctx.service, &ctx.op));
        }
        self.run(ctx, &input)
    }
}
