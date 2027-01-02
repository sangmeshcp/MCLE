#![forbid(unsafe_code)]
//! The REST API control plane. Each API is one document in the store that
//! `mcle_cloud_aws::apigw` describes, which the invoke URL facade reads.

mod domains;
mod extras;
#[path = "../gen/mod.rs"]
pub mod gen;
mod keys;
mod models;
mod openapi;
mod patch;
mod validate;

use mcle_cloud_aws::apigw::NS;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, FidelityLevel, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use patch::{members, Kind};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, PoisonError};

pub struct ApiGateway {
    host: Host,
    /// Serialises read-modify-write of documents; clients create resources in parallel.
    write: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ApiGateway {
        host: host.clone(),
        write: Mutex::default(),
    })
}

pub(crate) fn bad_request(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg.into()).with_code("BadRequestException")
}

pub(crate) fn not_found(kind: &str, id: &str) -> CloudError {
    CloudError::not_found(format!("Invalid {kind} identifier specified {id}"))
        .with_code("NotFoundException")
}

pub(crate) fn conflict(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, msg.into()).with_code("ConflictException")
}

pub(crate) fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn items(values: Vec<Value>) -> OpOutput {
    OpOutput::json(json!({ "item": values }))
}

fn without(v: &Value, keys: &[&str]) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        for k in keys {
            o.remove(*k);
        }
    }
    v
}

/// A resource as `GetResource` shows it: method names only, unless embedded.
fn resource_view(r: &Value, embed: bool) -> Value {
    let mut r = r.clone();
    if !embed {
        if let Some(m) = r["resourceMethods"].as_object_mut() {
            for v in m.values_mut() {
                *v = json!({});
            }
        }
    }
    r
}

/// Recomputes the `path` of every resource from the parent links.
fn set_paths(resources: &mut Map<String, Value>) {
    let paths: Vec<(String, String)> = resources
        .keys()
        .map(|id| {
            let mut parts = vec![];
            let mut at = resources.get(id);
            while let Some(r) = at.filter(|_| parts.len() <= resources.len()) {
                if let Some(p) = r["pathPart"].as_str() {
                    parts.push(p.to_string());
                }
                at = r["parentId"].as_str().and_then(|p| resources.get(p));
            }
            parts.reverse();
            (id.clone(), format!("/{}", parts.join("/")))
        })
        .collect();
    for (id, path) in paths {
        if let Some(r) = resources.get_mut(&id) {
            r["path"] = json!(path);
        }
    }
}

/// Whether `parent` already has a child `part`, or a different variable one.
fn sibling_conflict(resources: &Map<String, Value>, parent: &str, part: &str, me: &str) -> bool {
    resources.iter().any(|(id, r)| {
        let other = r["pathPart"].as_str().unwrap_or_default();
        id != me
            && r["parentId"] == parent
            && (other == part || other.starts_with('{') && part.starts_with('{'))
    })
}

fn descendants(resources: &Map<String, Value>, id: &str) -> Vec<String> {
    let mut out = vec![id.to_string()];
    let mut i = 0;
    while i < out.len() {
        let parent = out[i].clone();
        out.extend(
            resources
                .iter()
                .filter(|(c, r)| r["parentId"] == parent.as_str() && !out.contains(c))
                .map(|(c, _)| c.clone())
                .collect::<Vec<_>>(),
        );
        i += 1;
    }
    out
}

impl ApiGateway {
    /// Epoch seconds, as `restJson1` timestamps are written.
    pub(crate) fn now(&self) -> i64 {
        self.host.clock.now().unix_timestamp()
    }

    pub(crate) fn id(&self, len: usize) -> String {
        self.host.ids.alnum(len).to_ascii_lowercase()
    }

    fn key(ctx: &RequestContext, api_id: &str) -> String {
        let (account, region) = scope(ctx);
        format!("{account}/{region}/{api_id}")
    }

    pub(crate) fn load(&self, ctx: &RequestContext, api_id: &str) -> Result<Value, CloudError> {
        self.host
            .state
            .get(NS, &ctx.sandbox, &Self::key(ctx, api_id))
            .filter(|d| d["kind"] == "REST")
            .ok_or_else(|| not_found("API", api_id))
    }

    fn save(&self, ctx: &RequestContext, doc: &Value) {
        let id = doc["api"]["id"].as_str().unwrap_or_default();
        self.host
            .state
            .put(NS, &ctx.sandbox, &Self::key(ctx, id), doc.clone());
    }

    fn rest_api_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("restApiId").unwrap_or_default();
        Ok(match op {
            "CreateRestApi" => {
                let mut b = members(&input.body);
                validate::rest_api(&b)?;
                let (api_id, root) = (self.id(10), self.id(10));
                b.insert("id".into(), json!(api_id));
                b.insert("createdDate".into(), json!(self.now()));
                b.insert("rootResourceId".into(), json!(root));
                b.insert("apiStatus".into(), json!("AVAILABLE"));
                b.entry("apiKeySource").or_insert(json!("HEADER"));
                b.entry("disableExecuteApiEndpoint").or_insert(json!(false));
                let config = b
                    .entry("endpointConfiguration")
                    .or_insert_with(|| json!({"types": ["EDGE"]}));
                if config["ipAddressType"].is_null() {
                    config["ipAddressType"] = json!("ipv4");
                }
                let view = Value::Object(b.clone());
                let mut doc = json!({
                    "kind": "REST", "api": b, "resources": {}, "authorizers": {},
                    "deployments": {}, "stages": {},
                });
                doc["resources"][&root] = json!({"id": root, "path": "/"});
                models::defaults(&mut doc);
                doc["validators"] = json!({});
                self.save(ctx, &doc);
                OpOutput::json_status(201, view)
            }
            "GetRestApi" => OpOutput::json(self.load(ctx, id)?["api"].clone()),
            "GetRestApis" => {
                let (account, region) = scope(ctx);
                let prefix = format!("{account}/{region}/");
                items(
                    self.host
                        .state
                        .list(NS, &ctx.sandbox, &prefix)
                        .into_iter()
                        .filter(|(_, d)| d["kind"] == "REST")
                        .map(|(_, d)| d["api"].clone())
                        .collect(),
                )
            }
            "UpdateRestApi" => {
                let mut doc = self.load(ctx, id)?;
                let mut api = doc["api"].clone();
                patch::apply(
                    &mut api,
                    &input.body,
                    &[
                        ("name", "name", Kind::Text),
                        ("description", "description", Kind::Text),
                        ("version", "version", Kind::Text),
                        ("apiKeySource", "apiKeySource", Kind::Text),
                        (
                            "disableExecuteApiEndpoint",
                            "disableExecuteApiEndpoint",
                            Kind::Bool,
                        ),
                        ("binaryMediaTypes", "binaryMediaTypes", Kind::List),
                        ("policy", "policy", Kind::Text),
                        (
                            "minimumCompressionSize",
                            "minimumCompressionSize",
                            Kind::Int,
                        ),
                    ],
                )?;
                validate::rest_api(&api.as_object().cloned().unwrap_or_default())?;
                doc["api"] = api.clone();
                self.save(ctx, &doc);
                OpOutput::json(api)
            }
            _ => {
                self.load(ctx, id)?;
                if domains::mapped(self, ctx, id) {
                    return Err(bad_request(
                        "Please remove all base path mappings related to the RestApi in your domain before deleting it",
                    ));
                }
                self.host
                    .state
                    .delete(NS, &ctx.sandbox, &Self::key(ctx, id));
                OpOutput::empty(202)
            }
        })
    }

    fn resource_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut doc = self.load(ctx, input.param("restApiId").unwrap_or_default())?;
        let id = input.param("resourceId").unwrap_or_default().to_string();
        let embed = input
            .query
            .iter()
            .any(|(k, v)| k == "embed" && v == "methods");
        let mut resources = doc["resources"].as_object().cloned().unwrap_or_default();
        if op == "GetResources" {
            let mut all: Vec<Value> = resources
                .values()
                .map(|r| resource_view(r, embed))
                .collect();
            all.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
            return Ok(items(all));
        }
        if op == "CreateResource" {
            let parent = input.param("parentId").unwrap_or_default().to_string();
            if !resources.contains_key(&parent) {
                return Err(not_found("Resource", &parent));
            }
            let part = input.body["pathPart"].as_str().unwrap_or_default();
            validate::path_part(part)?;
            if resources[&parent]["pathPart"]
                .as_str()
                .is_some_and(|p| p.ends_with("+}"))
            {
                return Err(bad_request(
                    "A greedy path variable cannot have child resources",
                ));
            }
            if sibling_conflict(&resources, &parent, part, "") {
                return Err(conflict("Another resource with the same parent already has this name, or a variable sibling exists"));
            }
            let new = self.id(6);
            resources.insert(
                new.clone(),
                json!({"id": new, "parentId": parent, "pathPart": part}),
            );
            set_paths(&mut resources);
            let out = resources[&new].clone();
            doc["resources"] = Value::Object(resources);
            self.save(ctx, &doc);
            return Ok(OpOutput::json_status(201, out));
        }
        let existing = resources
            .get(&id)
            .cloned()
            .ok_or_else(|| not_found("Resource", &id))?;
        Ok(match op {
            "GetResource" => OpOutput::json(resource_view(&existing, embed)),
            "UpdateResource" => {
                let mut r = existing;
                patch::apply(
                    &mut r,
                    &input.body,
                    &[
                        ("pathPart", "pathPart", Kind::Text),
                        ("parentId", "parentId", Kind::Text),
                    ],
                )?;
                let (part, parent) = (
                    r["pathPart"].as_str().unwrap_or_default().to_string(),
                    r["parentId"].as_str().unwrap_or_default().to_string(),
                );
                validate::path_part(&part)?;
                if !resources.contains_key(&parent)
                    || descendants(&resources, &id).contains(&parent)
                {
                    return Err(bad_request("Invalid parent resource"));
                }
                if sibling_conflict(&resources, &parent, &part, &id) {
                    return Err(conflict(
                        "Another resource with the same parent already has this name",
                    ));
                }
                resources.insert(id.clone(), r);
                set_paths(&mut resources);
                let out = resources[&id].clone();
                doc["resources"] = Value::Object(resources);
                self.save(ctx, &doc);
                OpOutput::json(resource_view(&out, false))
            }
            _ => {
                if existing["parentId"].is_null() {
                    return Err(bad_request("The root resource cannot be deleted"));
                }
                for child in descendants(&resources, &id) {
                    resources.remove(&child);
                }
                doc["resources"] = Value::Object(resources);
                self.save(ctx, &doc);
                OpOutput::empty(202)
            }
        })
    }

    /// Methods, their integrations and both kinds of responses, which live inside a resource.
    fn method_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut doc = self.load(ctx, input.param("restApiId").unwrap_or_default())?;
        let rid = input.param("resourceId").unwrap_or_default().to_string();
        let method = input
            .param("httpMethod")
            .unwrap_or_default()
            .to_ascii_uppercase();
        let status = input.param("statusCode").unwrap_or_default().to_string();
        let mut resource = doc["resources"]
            .get(&rid)
            .cloned()
            .ok_or_else(|| not_found("Resource", &rid))?;
        let current = resource["resourceMethods"].get(&method).cloned();
        let missing = |what: &str| not_found(what, &method);
        let (verb, noun) = ["Put", "Get", "Update", "Delete"]
            .into_iter()
            .find_map(|v| op.strip_prefix(v).map(|n| (v, n)))
            .ok_or_else(|| CloudError::not_implemented(&ctx.service, op))?;

        if noun == "Method" && verb == "Put" {
            let allowed = [
                "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "ANY",
            ];
            if !allowed.contains(&method.as_str()) {
                return Err(bad_request(format!("Invalid HTTP method {method}")));
            }
            if current.is_some() {
                return Err(conflict("Method already exists for this resource"));
            }
            let mut b = members(&input.body);
            b.entry("authorizationType").or_insert(json!("NONE"));
            b.entry("apiKeyRequired").or_insert(json!(false));
            validate::method(&b, &doc)?;
            b.insert("httpMethod".into(), json!(method));
            resource["resourceMethods"][&method] = Value::Object(b.clone());
            doc["resources"][&rid] = resource;
            self.save(ctx, &doc);
            return Ok(OpOutput::json_status(201, Value::Object(b)));
        }
        let mut m = current.ok_or_else(|| missing("Method"))?;
        // The member of the method that the operation addresses, and its key below that.
        let (slot, key): (Vec<&str>, Option<&str>) = match noun {
            "Method" => (vec![], None),
            "Integration" => (vec!["methodIntegration"], None),
            "MethodResponse" => (vec!["methodResponses"], Some(status.as_str())),
            "IntegrationResponse" => (
                vec!["methodIntegration", "integrationResponses"],
                Some(status.as_str()),
            ),
            _ => return Err(CloudError::not_implemented(&ctx.service, op)),
        };
        if noun == "IntegrationResponse" && !m["methodIntegration"].is_object() {
            return Err(missing("Integration"));
        }
        let what = match noun {
            "MethodResponse" => "Response status code",
            "IntegrationResponse" => "Integration response",
            other => other,
        };
        let existing = {
            let mut at = &m;
            for k in slot.iter().copied().chain(key) {
                at = &at[k];
            }
            at.is_object().then(|| at.clone())
        };
        let new = match verb {
            "Put" => {
                let mut b = members(&input.body);
                match noun {
                    "Integration" => {
                        // The integration's own verb arrives under `httpMethod`.
                        b.remove("requestHttpMethod");
                        b.entry("connectionType").or_insert(json!("INTERNET"));
                        b.entry("passthroughBehavior")
                            .or_insert(json!("WHEN_NO_MATCH"));
                        b.entry("timeoutInMillis").or_insert(json!(29000));
                        b.entry("cacheNamespace").or_insert(json!(rid));
                        validate::integration(&b, &ctx.public_base_url)?;
                        b.entry("cacheKeyParameters").or_insert(json!([]));
                    }
                    "MethodResponse" => {
                        if existing.is_some() {
                            return Err(conflict("Response already exists for this resource"));
                        }
                        b.insert("statusCode".into(), json!(status));
                        if let Some(o) = b.get("responseModels").and_then(Value::as_object) {
                            if let Some(n) = o
                                .values()
                                .filter_map(Value::as_str)
                                .find(|n| doc["models"].get(*n).is_none() && *n != "Empty")
                            {
                                return Err(bad_request(format!("Invalid model name {n}")));
                            }
                        }
                    }
                    _ => {
                        b.insert("statusCode".into(), json!(status));
                        validate::integration_response(&b)?;
                    }
                }
                Value::Object(b)
            }
            _ => existing.ok_or_else(|| missing(what))?,
        };
        if verb == "Get" {
            return Ok(OpOutput::json(new));
        }
        let mut new = new;
        if verb == "Update" {
            let allowed: &[(&str, &str, Kind)] = match noun {
                "Method" => &[
                    ("authorizationType", "authorizationType", Kind::Text),
                    ("authorizerId", "authorizerId", Kind::Text),
                    ("apiKeyRequired", "apiKeyRequired", Kind::Bool),
                    ("operationName", "operationName", Kind::Text),
                    ("requestParameters", "requestParameters", Kind::Map(true)),
                    ("authorizationScopes", "authorizationScopes", Kind::List),
                    ("requestModels", "requestModels", Kind::Map(false)),
                    ("requestValidatorId", "requestValidatorId", Kind::Text),
                ],
                "Integration" => &[
                    ("httpMethod", "httpMethod", Kind::Text),
                    ("uri", "uri", Kind::Text),
                    ("timeoutInMillis", "timeoutInMillis", Kind::Int),
                    ("passthroughBehavior", "passthroughBehavior", Kind::Text),
                    ("requestTemplates", "requestTemplates", Kind::Map(false)),
                    ("requestParameters", "requestParameters", Kind::Map(false)),
                    ("contentHandling", "contentHandling", Kind::Text),
                    ("connectionType", "connectionType", Kind::Text),
                    ("credentials", "credentials", Kind::Text),
                ],
                "MethodResponse" => &[
                    ("responseParameters", "responseParameters", Kind::Map(true)),
                    ("responseModels", "responseModels", Kind::Map(false)),
                ],
                _ => &[
                    ("selectionPattern", "selectionPattern", Kind::Text),
                    ("responseTemplates", "responseTemplates", Kind::Map(false)),
                    ("responseParameters", "responseParameters", Kind::Map(false)),
                    ("contentHandling", "contentHandling", Kind::Text),
                ],
            };
            patch::apply(&mut new, &input.body, allowed)?;
            let o = new.as_object().cloned().unwrap_or_default();
            match noun {
                "Method" => validate::method(&o, &doc)?,
                "Integration" => validate::integration(&o, &ctx.public_base_url)?,
                "IntegrationResponse" => validate::integration_response(&o)?,
                _ => {}
            }
        }
        // Walk to the object holding the addressed member, creating maps on the way.
        let mut path: Vec<&str> = slot.clone();
        path.extend(key);
        match path.split_last() {
            None if verb == "Delete" => {
                if let Some(o) = resource["resourceMethods"].as_object_mut() {
                    o.remove(&method);
                }
            }
            None => resource["resourceMethods"][&method] = new.clone(),
            Some((last, parents)) => {
                let mut at = &mut m;
                for k in parents {
                    at = &mut at[*k];
                }
                if verb == "Delete" {
                    if let Some(o) = at.as_object_mut() {
                        o.remove(*last);
                    }
                } else {
                    at[*last] = new.clone();
                }
                resource["resourceMethods"][&method] = m;
            }
        }
        doc["resources"][&rid] = resource;
        self.save(ctx, &doc);
        Ok(match verb {
            "Delete" => OpOutput::empty(204),
            "Put" => OpOutput::json_status(201, new),
            _ => OpOutput::json_status(if noun == "MethodResponse" { 201 } else { 200 }, new),
        })
    }

    fn deploy(&self, doc: &mut Value, b: &Map<String, Value>) -> Result<Value, CloudError> {
        let resources = doc["resources"].clone();
        let methods: Vec<&Value> = resources
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(_, r)| r["resourceMethods"].as_object())
            .flat_map(|m| m.values())
            .collect();
        if methods.is_empty() {
            return Err(bad_request("The REST API doesn't contain any methods"));
        }
        if methods.iter().any(|m| !m["methodIntegration"].is_object()) {
            return Err(bad_request("No integration defined for method"));
        }
        let mut resources = resources;
        models::resolve(doc, &mut resources)?;
        let id = self.id(6);
        let now = self.now();
        let mut d = json!({"id": id, "createdDate": now});
        if let Some(desc) = b.get("description") {
            d["description"] = desc.clone();
        }
        let mut stored = d.clone();
        stored["config"] = json!({"resources": resources, "authorizers": doc["authorizers"],
            "gatewayResponses": doc["gatewayResponses"]});
        doc["deployments"][&id] = stored;
        if let Some(stage) = b
            .get("stageName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if doc["stages"][stage].is_null() {
                stage_name(stage)?;
                doc["stages"][stage] = json!({"stageName": stage, "createdDate": now});
                if let Some(v) = b.get("stageDescription") {
                    doc["stages"][stage]["description"] = v.clone();
                }
            }
            doc["stages"][stage]["deploymentId"] = json!(id);
            doc["stages"][stage]["lastUpdatedDate"] = json!(now);
            if let Some(v) = b.get("variables") {
                doc["stages"][stage]["variables"] = v.clone();
            }
        }
        Ok(d)
    }

    fn deployment_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut doc = self.load(ctx, input.param("restApiId").unwrap_or_default())?;
        let id = input.param("deploymentId").unwrap_or_default().to_string();
        Ok(match op {
            "CreateDeployment" => {
                let b = members(&input.body);
                validate::stage(&b)?;
                let d = self.deploy(&mut doc, &b)?;
                self.save(ctx, &doc);
                OpOutput::json_status(201, d)
            }
            "GetDeployments" => OpOutput::json(json!({"item": doc["deployments"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(_, d)| without(d, &["config"]))
                .collect::<Vec<_>>()})),
            _ => {
                let mut d = doc["deployments"]
                    .get(&id)
                    .cloned()
                    .ok_or_else(|| not_found("Deployment", &id))?;
                match op {
                    "GetDeployment" => OpOutput::json(without(&d, &["config"])),
                    "UpdateDeployment" => {
                        patch::apply(
                            &mut d,
                            &input.body,
                            &[("description", "description", Kind::Text)],
                        )?;
                        let out = without(&d, &["config"]);
                        doc["deployments"][&id] = d;
                        self.save(ctx, &doc);
                        OpOutput::json(out)
                    }
                    _ => {
                        if doc["stages"]
                            .as_object()
                            .is_some_and(|s| s.values().any(|s| s["deploymentId"] == id.as_str()))
                        {
                            return Err(bad_request("Active stages pointing to this deployment must be moved or deleted"));
                        }
                        if let Some(o) = doc["deployments"].as_object_mut() {
                            o.remove(&id);
                        }
                        self.save(ctx, &doc);
                        OpOutput::empty(202)
                    }
                }
            }
        })
    }

    fn stage_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut doc = self.load(ctx, input.param("restApiId").unwrap_or_default())?;
        let name = input.param("stageName").unwrap_or_default().to_string();
        let deployment_exists = |doc: &Value, v: &Value| {
            let id = v["deploymentId"].as_str().unwrap_or_default();
            doc["deployments"]
                .get(id)
                .map(|_| ())
                .ok_or_else(|| not_found("Deployment", id))
        };
        Ok(match op {
            "CreateStage" => {
                let b = members(&input.body);
                validate::stage(&b)?;
                let mut v = Value::Object(b);
                let name = v["stageName"].as_str().unwrap_or_default().to_string();
                stage_name(&name)?;
                if doc["stages"].get(&name).is_some() {
                    return Err(conflict("Stage already exists"));
                }
                deployment_exists(&doc, &v)?;
                v["createdDate"] = json!(self.now());
                v["lastUpdatedDate"] = json!(self.now());
                doc["stages"][&name] = v.clone();
                self.save(ctx, &doc);
                OpOutput::json_status(201, v)
            }
            "GetStages" => {
                let wanted = input.query("deploymentId");
                items(
                    doc["stages"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(_, s)| s.clone())
                        .filter(|s| wanted.is_none_or(|w| s["deploymentId"] == w))
                        .collect(),
                )
            }
            _ => {
                let mut v = doc["stages"]
                    .get(&name)
                    .cloned()
                    .ok_or_else(|| not_found("Stage", &name))?;
                match op {
                    "GetStage" => OpOutput::json(v),
                    "UpdateStage" => {
                        patch::apply(
                            &mut v,
                            &input.body,
                            &[
                                ("description", "description", Kind::Text),
                                ("deploymentId", "deploymentId", Kind::Text),
                                ("variables", "variables", Kind::Map(false)),
                            ],
                        )?;
                        deployment_exists(&doc, &v)?;
                        v["lastUpdatedDate"] = json!(self.now());
                        doc["stages"][&name] = v.clone();
                        self.save(ctx, &doc);
                        OpOutput::json(v)
                    }
                    _ => {
                        if let Some(o) = doc["stages"].as_object_mut() {
                            o.remove(&name);
                        }
                        self.save(ctx, &doc);
                        OpOutput::empty(202)
                    }
                }
            }
        })
    }

    fn authorizer_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut doc = self.load(ctx, input.param("restApiId").unwrap_or_default())?;
        let id = input.param("authorizerId").unwrap_or_default().to_string();
        let defaults = |b: &mut Map<String, Value>| {
            let kind = b.get("type").cloned().unwrap_or_default();
            b.entry("authType").or_insert(json!("custom"));
            if kind == "TOKEN" {
                b.entry("identitySource")
                    .or_insert(json!("method.request.header.Authorization"));
            }
        };
        Ok(match op {
            "CreateAuthorizer" => {
                let mut b = members(&input.body);
                defaults(&mut b);
                validate::authorizer(&b)?;
                let new = self.id(6);
                b.insert("id".into(), json!(new));
                let v = Value::Object(b);
                doc["authorizers"][&new] = v.clone();
                self.save(ctx, &doc);
                OpOutput::json_status(201, v)
            }
            "GetAuthorizers" => items(
                doc["authorizers"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(_, a)| a.clone())
                    .collect(),
            ),
            _ => {
                let mut v = doc["authorizers"]
                    .get(&id)
                    .cloned()
                    .ok_or_else(|| not_found("Authorizer", &id))?;
                match op {
                    "GetAuthorizer" => OpOutput::json(v),
                    "UpdateAuthorizer" => {
                        patch::apply(
                            &mut v,
                            &input.body,
                            &[
                                ("name", "name", Kind::Text),
                                ("authorizerUri", "authorizerUri", Kind::Text),
                                ("identitySource", "identitySource", Kind::Text),
                                (
                                    "authorizerResultTtlInSeconds",
                                    "authorizerResultTtlInSeconds",
                                    Kind::Int,
                                ),
                                ("authorizerCredentials", "authorizerCredentials", Kind::Text),
                                (
                                    "identityValidationExpression",
                                    "identityValidationExpression",
                                    Kind::Text,
                                ),
                            ],
                        )?;
                        validate::authorizer(&v.as_object().cloned().unwrap_or_default())?;
                        doc["authorizers"][&id] = v.clone();
                        self.save(ctx, &doc);
                        OpOutput::json(v)
                    }
                    _ => {
                        let used = doc["resources"].as_object().is_some_and(|r| {
                            r.values().any(|r| {
                                r["resourceMethods"].as_object().is_some_and(|m| {
                                    m.values().any(|m| m["authorizerId"] == id.as_str())
                                })
                            })
                        });
                        if used {
                            return Err(conflict(
                                "Cannot delete authorizer, it is referenced in a method",
                            ));
                        }
                        if let Some(o) = doc["authorizers"].as_object_mut() {
                            o.remove(&id);
                        }
                        self.save(ctx, &doc);
                        OpOutput::empty(202)
                    }
                }
            }
        })
    }

    /// Tags of an API, stage, API key or usage plan ARN.
    fn tags(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let arn = input.param("resourceArn").unwrap_or_default();
        let invalid = || not_found("resource", arn);
        if mcle_cloud_aws::foreign_arn(&ctx.scope, arn) {
            return Err(invalid());
        }
        let path = arn.split_once("::/").ok_or_else(invalid)?.1;
        let parts: Vec<&str> = path.split('/').collect();
        let apply = |target: &mut Value| -> (Map<String, Value>, bool) {
            let mut tags = target["tags"].as_object().cloned().unwrap_or_default();
            match op {
                "TagResource" => tags.extend(members(&input.body["tags"])),
                "UntagResource" => {
                    for (k, v) in &input.query {
                        if k == "tagKeys" {
                            tags.remove(v);
                        }
                    }
                }
                _ => return (tags, false),
            }
            target["tags"] = Value::Object(tags.clone());
            (tags, true)
        };
        let (tags, changed) = match parts.as_slice() {
            [kind @ ("domainnames" | "vpclinks"), id] => {
                use mcle_cloud_aws::apigw_domains::{DOMAINS_NS, VPC_LINKS_NS};
                let ns = if *kind == "domainnames" {
                    DOMAINS_NS
                } else {
                    VPC_LINKS_NS
                };
                let key = Self::key(ctx, id);
                let mut v = self
                    .host
                    .state
                    .get(ns, &ctx.sandbox, &key)
                    .ok_or_else(invalid)?;
                let (tags, changed) = apply(&mut v);
                if changed {
                    self.host.state.put(ns, &ctx.sandbox, &key, v);
                }
                (tags, changed)
            }
            ["restapis", id, rest @ ..] => {
                let mut doc = self.load(ctx, id)?;
                let target = match rest {
                    [] => &mut doc["api"],
                    ["stages", s] => doc["stages"].get_mut(*s).ok_or_else(invalid)?,
                    _ => return Err(invalid()),
                };
                let (tags, changed) = apply(target);
                if changed {
                    self.save(ctx, &doc);
                }
                (tags, changed)
            }
            [kind @ ("apikeys" | "usageplans"), id] => {
                let ns = if *kind == "apikeys" {
                    mcle_cloud_aws::apigw::KEYS_NS
                } else {
                    mcle_cloud_aws::apigw::PLANS_NS
                };
                let key = Self::key(ctx, id);
                let mut v = self
                    .host
                    .state
                    .get(ns, &ctx.sandbox, &key)
                    .ok_or_else(invalid)?;
                let (tags, changed) = apply(&mut v);
                if changed {
                    self.host.state.put(ns, &ctx.sandbox, &key, v);
                }
                (tags, changed)
            }
            _ => return Err(invalid()),
        };
        Ok(if changed {
            OpOutput::empty(204)
        } else {
            OpOutput::json(json!({ "tags": tags }))
        })
    }

    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.write.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let _guard = self.lock();
        let op = ctx.op.as_str();
        match op {
            "GetTags" | "TagResource" | "UntagResource" => self.tags(ctx, op, input),
            "ImportRestApi" | "PutRestApi" => self.import_op(ctx, op, input),
            "GetExport" => self.export(ctx, input),
            "GetAccount" | "UpdateAccount" => self.account_settings(ctx, op, input),
            "GetUsage" => self.usage(ctx, input),
            "ImportApiKeys" => self.import_keys(ctx, input),
            _ if op.contains("Documentation") => self.documentation_op(ctx, op, input),
            _ if op.contains("GatewayResponse") => self.gateway_response_op(ctx, op, input),
            _ if op.contains("ClientCertificate") => self.certificate_op(ctx, op, input),
            _ if op.contains("BasePathMapping") => self.mapping_op(ctx, op, input),
            _ if op.contains("DomainName") => self.domain_op(ctx, op, input),
            _ if op.contains("VpcLink") => self.vpc_link_op(ctx, op, input),
            _ if op.contains("RequestValidator") => self.validator_op(ctx, op, input),
            _ if op.contains("Model") => self.model_op(ctx, op, input),
            _ if op.contains("RestApi") => self.rest_api_op(ctx, op, input),
            _ if op.contains("UsagePlan") => self.usage_plan_op(ctx, op, input),
            _ if op.contains("ApiKey") => self.api_key_op(ctx, op, input),
            _ if op.contains("Method") || op.contains("Integration") => {
                self.method_op(ctx, op, input)
            }
            _ if op.contains("Resource") => self.resource_op(ctx, op, input),
            _ if op.contains("Deployment") => self.deployment_op(ctx, op, input),
            _ if op.contains("Stage") => self.stage_op(ctx, op, input),
            _ if op.contains("Authorizer") => self.authorizer_op(ctx, op, input),
            _ => Err(CloudError::not_implemented(&ctx.service, op)),
        }
    }
}

fn stage_name(name: &str) -> Result<(), CloudError> {
    let ok = !name.is_empty()
        && name.len() <= 128
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if ok {
        Ok(())
    } else {
        Err(bad_request("Stage name only allows a-zA-Z0-9_"))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ApiGateway {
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
            .any(|o| o.name == ctx.op && o.level == FidelityLevel::L0)
        {
            return Err(CloudError::not_implemented(&ctx.service, &ctx.op));
        }
        if ctx.op == "TestInvokeMethod" {
            return self.test_invoke(ctx, &input).await;
        }
        self.run(ctx, &input)
    }
}
