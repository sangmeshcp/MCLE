#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{self, defaults, Kind, Ocids, WORK_REQUEST};
use mcle_sdk::{
    CloudAdapter, CloudError, CrudTarget, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

static LB: Kind = Kind::new(
    "LoadBalancer",
    "LoadBalancers",
    "loadBalancerId",
    "loadbalancer",
    "ACTIVE",
);

/// Core subnets a load balancer is placed in.
static SUBNET: Kind = Kind::new("Subnet", "Subnets", "subnetId", "subnet", "AVAILABLE");

const SHAPES: [&str; 4] = ["flexible", "10Mbps", "100Mbps", "400Mbps"];
const POLICIES: [&str; 3] = ["ROUND_ROBIN", "LEAST_CONNECTIONS", "IP_HASH"];
const PROTOCOLS: [&str; 3] = ["HTTP", "HTTP2", "TCP"];

/// Load balancers. Backend sets, backends and listeners are named parts of their load
/// balancer's record, as the API returns them; every change finishes as a work request.
pub struct LoadBalancing {
    ocids: Ocids,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(LoadBalancing {
        ocids: Ocids::new(host),
        host: host.clone(),
    })
}

fn obj(v: &Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn backend(b: &Value) -> Value {
    let mut m = obj(b);
    let name = format!(
        "{}:{}",
        b["ipAddress"].as_str().unwrap_or_default(),
        b["port"]
    );
    m.insert("name".into(), json!(name));
    defaults(
        &mut m,
        json!({"weight": 1, "backup": false, "drain": false, "offline": false, "maxConnections": null}),
    );
    Value::Object(m)
}

fn backend_set(b: &Value) -> Value {
    let mut m = obj(b);
    let backends: Vec<Value> = b["backends"]
        .as_array()
        .into_iter()
        .flatten()
        .map(backend)
        .collect();
    m.insert("backends".into(), json!(backends));
    let mut hc = obj(&b["healthChecker"]);
    defaults(
        &mut hc,
        json!({"port": 0, "urlPath": "/", "returnCode": 200, "retries": 3, "timeoutInMillis": 3000,
            "intervalInMillis": 10000, "responseBodyRegex": "", "isForcePlainText": false}),
    );
    m.insert("healthChecker".into(), Value::Object(hc));
    defaults(
        &mut m,
        json!({"sslConfiguration": null, "sessionPersistenceConfiguration": null,
            "lbCookieSessionPersistenceConfiguration": null, "backendMaxConnections": null}),
    );
    Value::Object(m)
}

fn listener(b: &Value) -> Value {
    let mut m = obj(b);
    let mut conn = obj(&b["connectionConfiguration"]);
    defaults(
        &mut conn,
        json!({"idleTimeout": 60, "backendTcpProxyProtocolVersion": null, "backendTcpProxyProtocolOptions": []}),
    );
    m.insert("connectionConfiguration".into(), Value::Object(conn));
    defaults(
        &mut m,
        json!({"hostnameNames": [], "pathRouteSetName": null, "sslConfiguration": null,
            "ruleSetNames": [], "routingPolicyName": null}),
    );
    Value::Object(m)
}

/// Named parts kept in a map on the load balancer: (noun, field, name in body, path param,
/// the listener field that refers to them).
const PARTS: [(&str, &str, &str, &str, &str); 6] = [
    ("Hostname", "hostnames", "name", "name", "hostnameNames"),
    (
        "PathRouteSet",
        "pathRouteSets",
        "name",
        "pathRouteSetName",
        "pathRouteSetName",
    ),
    ("RuleSet", "ruleSets", "name", "ruleSetName", "ruleSetNames"),
    (
        "Certificate",
        "certificates",
        "certificateName",
        "certificateName",
        "",
    ),
    (
        "RoutingPolicy",
        "routingPolicies",
        "name",
        "routingPolicyName",
        "routingPolicyName",
    ),
    ("SSLCipherSuite", "sslCipherSuites", "name", "name", ""),
];

fn refers(l: &Value, field: &str, name: &str) -> bool {
    match &l[field] {
        Value::Array(a) => a.iter().any(|v| v == name),
        v => v == name,
    }
}

fn named<'a>(map: &'a Value, name: &str, what: &str, lb: &str) -> Result<&'a Value, CloudError> {
    map.get(name)
        .filter(|v| !v.is_null())
        .ok_or_else(|| ocid::not_found(what, &format!("{name} on {lb}")))
}

impl LoadBalancing {
    /// Records a finished load-balancer work request and returns the `202` that names it.
    fn work_request(
        &self,
        ctx: &RequestContext,
        lb: &Value,
        kind: &str,
    ) -> Result<OpOutput, CloudError> {
        let id = self.ocids.new_ocid(ctx, "loadbalancerworkrequest");
        let now = self.ocids.now();
        let wr = json!({
            "id": id,
            "loadBalancerId": lb["id"],
            "type": kind,
            "lifecycleState": "SUCCEEDED",
            "message": "Work request completed",
            "errorDetails": [],
            "timeAccepted": now,
            "timeFinished": now,
        });
        let t = CrudTarget {
            id: id.clone(),
            name: id.clone(),
            parent: lb["id"].as_str().unwrap_or_default().to_string(),
        };
        mcle_engine_crud::CrudEngine::new(&self.host).create(
            &ctx.sandbox,
            "oci.loadbalancerworkrequest",
            &t,
            wr,
        )?;
        Ok(OpOutput::empty(202).with_header(WORK_REQUEST, id))
    }

    fn work_requests(&self, ctx: &RequestContext, lb: &str) -> Vec<Value> {
        let mut recs = mcle_engine_crud::CrudEngine::new(&self.host).list(
            &ctx.sandbox,
            "oci.loadbalancerworkrequest",
            lb,
        );
        recs.retain(|r| r.parent == lb);
        recs.sort_by_key(|r| r.created);
        recs.into_iter().map(|r| r.body).collect()
    }

    fn lb(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        self.ocids
            .get(ctx, &LB, input.param("loadBalancerId").unwrap_or_default())
    }

    /// Applies `change` to the load balancer's record and finishes it as a work request.
    fn modify(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        kind: &str,
        change: impl FnOnce(&mut Value) -> Result<(), CloudError>,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("loadBalancerId").unwrap_or_default();
        let (body, ()) = self.ocids.modify(ctx, &LB, id, change)?;
        self.work_request(ctx, &body, kind)
    }

    fn create_lb(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut b = obj(&input.body);
        let subnets: Vec<String> = input.body["subnetIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(str::to_string))
            .collect();
        let mut cidr = String::new();
        for s in &subnets {
            cidr = self.ocids.get(ctx, &SUBNET, s)?["cidrBlock"]
                .as_str()
                .unwrap_or_default()
                .to_string();
        }
        let shape = b
            .get("shapeName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !SHAPES.contains(&shape.as_str()) {
            return Err(ocid::invalid(format!("Shape {shape} is not valid")));
        }
        let private = b.get("isPrivate").and_then(Value::as_bool).unwrap_or(false);
        let n = self.ocids.all(ctx, &LB, None).len() as u32;
        let ip = if private {
            let base: Vec<u32> = cidr
                .split('/')
                .next()
                .unwrap_or("10.0.0.0")
                .split('.')
                .filter_map(|o| o.parse().ok())
                .collect();
            format!(
                "{}.{}.{}.{}",
                base.first().unwrap_or(&10),
                base.get(1).unwrap_or(&0),
                base.get(2).unwrap_or(&0),
                200 + n
            )
        } else {
            format!("203.0.113.{}", 10 + n)
        };
        let mut sets = Map::new();
        for (name, set) in input.body["backendSets"].as_object().into_iter().flatten() {
            let mut set = backend_set(set);
            set["name"] = json!(name);
            sets.insert(name.clone(), set);
        }
        let mut listeners = Map::new();
        for (name, l) in input.body["listeners"].as_object().into_iter().flatten() {
            let mut l = listener(l);
            l["name"] = json!(name);
            listeners.insert(name.clone(), l);
        }
        b.insert("backendSets".into(), Value::Object(sets));
        b.insert("listeners".into(), Value::Object(listeners));
        b.insert(
            "ipAddresses".into(),
            json!([{"ipAddress": ip, "isPublic": !private, "reservedIp": null}]),
        );
        defaults(
            &mut b,
            json!({"isPrivate": false, "networkSecurityGroupIds": [], "hostnames": {}, "certificates": {},
                "sslCipherSuites": {}, "pathRouteSets": {}, "ruleSets": {}, "routingPolicies": {},
                "isDeleteProtectionEnabled": false, "isRequestIdEnabled": false,
                "requestIdHeader": "X-Request-Id", "ipMode": "IPV4", "securityAttributes": {}}),
        );
        if shape == "flexible" && b.get("shapeDetails").is_none_or(Value::is_null) {
            return Err(ocid::invalid(
                "shapeDetails is required for the flexible shape",
            ));
        }
        let lb = self.ocids.create(ctx, &LB, b)?;
        self.work_request(ctx, &lb, "CreateLoadBalancer")
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let set_name = input
            .param("backendSetName")
            .unwrap_or_default()
            .to_string();
        let lb_id = input
            .param("loadBalancerId")
            .unwrap_or_default()
            .to_string();
        match op {
            "CreateLoadBalancer" => self.create_lb(ctx, input),
            "UpdateLoadBalancer" => self.modify(ctx, input, "UpdateLoadBalancer", |lb| {
                for (k, v) in obj(&input.body) {
                    if !v.is_null() {
                        lb[k.as_str()] = v;
                    }
                }
                Ok(())
            }),
            "DeleteLoadBalancer" => {
                let lb = self.lb(ctx, input)?;
                if lb["isDeleteProtectionEnabled"] == true {
                    return Err(ocid::conflict("Delete protection is enabled"));
                }
                self.ocids.delete(ctx, &LB, &lb_id)?;
                self.work_request(ctx, &lb, "DeleteLoadBalancer")
            }
            "GetLoadBalancer" | "ListLoadBalancers" => self
                .ocids
                .serve(ctx, std::slice::from_ref(&LB), op, input, &|_, _| Ok(()))
                .unwrap_or_else(|| Err(CloudError::not_implemented("loadbalancer", op))),
            "GetWorkRequest" => {
                let id = input.param("workRequestId").unwrap_or_default();
                mcle_engine_crud::CrudEngine::new(&self.host)
                    .get(&ctx.sandbox, "oci.loadbalancerworkrequest", id)
                    .map(|r| OpOutput::json(r.body))
                    .ok_or_else(|| ocid::not_found("WorkRequest", id))
            }
            "ListWorkRequests" => {
                self.lb(ctx, input)?;
                Ok(OpOutput::json(Value::Array(
                    self.work_requests(ctx, &lb_id),
                )))
            }
            "ListLoadBalancerHealths" => {
                let list: Vec<Value> = self
                    .ocids
                    .list(ctx, &LB, input)
                    .iter()
                    .map(|lb| json!({"loadBalancerId": lb["id"], "status": "OK"}))
                    .collect();
                Ok(OpOutput::json(json!(list)))
            }
            "GetBackendHealth" | "GetHealthChecker" => {
                let lb = self.lb(ctx, input)?;
                let set = named(&lb["backendSets"], &set_name, "BackendSet", &lb_id)?;
                if op == "GetHealthChecker" {
                    return Ok(OpOutput::json(set["healthChecker"].clone()));
                }
                let name = input.param("backendName").unwrap_or_default();
                let found = set["backends"].as_array().into_iter().flatten();
                if !found.into_iter().any(|b| b["name"] == name) {
                    return Err(ocid::not_found("Backend", name));
                }
                Ok(OpOutput::json(
                    json!({"status": "OK", "healthCheckResults": []}),
                ))
            }
            "UpdateHealthChecker" => self.modify(ctx, input, "UpdateHealthChecker", |lb| {
                named(&lb["backendSets"], &set_name, "BackendSet", &lb_id)?;
                let mut set = obj(&lb["backendSets"][set_name.as_str()]);
                set.insert("healthChecker".into(), input.body.clone());
                lb["backendSets"][set_name.as_str()] = backend_set(&Value::Object(set));
                Ok(())
            }),
            "ListListenerRules" => {
                let lb = self.lb(ctx, input)?;
                let name = input.param("listenerName").unwrap_or_default();
                let listener = named(&lb["listeners"], name, "Listener", &lb_id)?;
                let mut rules = Vec::new();
                for set in listener["ruleSetNames"].as_array().into_iter().flatten() {
                    let items = &lb["ruleSets"][set.as_str().unwrap_or_default()]["items"];
                    for rule in items.as_array().into_iter().flatten() {
                        rules.push(json!({"ruleSetName": set, "rule": rule}));
                    }
                }
                Ok(OpOutput::json(json!(rules)))
            }
            "UpdateLoadBalancerShape" => {
                let shape = input.body["shapeName"].as_str().unwrap_or_default();
                if !SHAPES.contains(&shape) {
                    return Err(ocid::invalid(format!("Shape {shape} is not valid")));
                }
                if shape == "flexible" && !input.body["shapeDetails"].is_object() {
                    return Err(ocid::invalid(
                        "shapeDetails is required for the flexible shape",
                    ));
                }
                self.modify(ctx, input, "UpdateShape", |lb| {
                    lb["shapeName"] = json!(shape);
                    lb["shapeDetails"] = input.body["shapeDetails"].clone();
                    Ok(())
                })
            }
            "UpdateNetworkSecurityGroups" => {
                self.modify(ctx, input, "UpdateNetworkSecurityGroups", |lb| {
                    lb["networkSecurityGroupIds"] = json!(input.body["networkSecurityGroupIds"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default());
                    Ok(())
                })
            }
            "ChangeLoadBalancerCompartment" => {
                let target = input.body["compartmentId"].as_str().unwrap_or_default();
                if target.is_empty() {
                    return Err(ocid::invalid("compartmentId is required"));
                }
                self.ocids.change_compartment(ctx, &LB, &lb_id, target)?;
                let lb = self.lb(ctx, input)?;
                self.work_request(ctx, &lb, "ChangeLoadBalancerCompartment")
            }
            "GetIcmpConfig" => {
                let lb = self.lb(ctx, input)?;
                let names = lb["icmpBackendSetNames"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let based = if names.is_empty() {
                    "VIP"
                } else {
                    "BACKEND_SET"
                };
                Ok(OpOutput::json(json!({
                    "icmpResponseBasedOn": based,
                    "icmpBackendSetNames": names,
                })))
            }
            "UpdateIcmpConfig" => self.modify(ctx, input, "UpdateIcmpConfig", |lb| {
                let names = input.body["icmpBackendSetNames"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                for n in &names {
                    let n = n.as_str().unwrap_or_default();
                    named(&lb["backendSets"], n, "BackendSet", &lb_id)?;
                }
                lb["icmpBackendSetNames"] = json!(names);
                Ok(())
            }),
            "ListShapes" => Ok(OpOutput::json(Value::Array(
                SHAPES.iter().map(|s| json!({"name": s})).collect(),
            ))),
            "ListPolicies" => Ok(OpOutput::json(Value::Array(
                POLICIES.iter().map(|s| json!({"name": s})).collect(),
            ))),
            "ListProtocols" => Ok(OpOutput::json(Value::Array(
                PROTOCOLS.iter().map(|s| json!({"name": s})).collect(),
            ))),
            "GetLoadBalancerHealth" => {
                let lb = self.lb(ctx, input)?;
                let total = lb["backendSets"].as_object().map_or(0, Map::len);
                Ok(OpOutput::json(json!({
                    "status": "OK",
                    "totalBackendSetCount": total,
                    "criticalStateBackendSetNames": [],
                    "warningStateBackendSetNames": [],
                    "unknownStateBackendSetNames": [],
                })))
            }
            "GetBackendSetHealth" => {
                let lb = self.lb(ctx, input)?;
                let set = named(&lb["backendSets"], &set_name, "BackendSet", &lb_id)?;
                let n = set["backends"].as_array().map_or(0, Vec::len);
                Ok(OpOutput::json(json!({
                    "status": "OK",
                    "totalBackendCount": n,
                    "criticalStateBackendNames": [],
                    "warningStateBackendNames": [],
                    "unknownStateBackendNames": [],
                })))
            }
            "CreateBackendSet" => self.modify(ctx, input, "CreateBackendSet", |lb| {
                let name = input.body["name"].as_str().unwrap_or_default();
                if !lb["backendSets"][name].is_null() {
                    return Err(ocid::conflict(format!("Backend set {name} already exists")));
                }
                lb["backendSets"][name] = backend_set(&input.body);
                Ok(())
            }),
            "ListBackendSets" => {
                let lb = self.lb(ctx, input)?;
                Ok(OpOutput::json(Value::Array(
                    obj(&lb["backendSets"]).into_values().collect(),
                )))
            }
            "GetBackendSet" => {
                let lb = self.lb(ctx, input)?;
                named(&lb["backendSets"], &set_name, "BackendSet", &lb_id)
                    .map(|s| OpOutput::json(s.clone()))
            }
            "UpdateBackendSet" => self.modify(ctx, input, "UpdateBackendSet", |lb| {
                named(&lb["backendSets"], &set_name, "BackendSet", &lb_id)?;
                let mut set = backend_set(&input.body);
                set["name"] = json!(set_name);
                lb["backendSets"][set_name.as_str()] = set;
                Ok(())
            }),
            "DeleteBackendSet" => self.modify(ctx, input, "DeleteBackendSet", |lb| {
                named(&lb["backendSets"], &set_name, "BackendSet", &lb_id)?;
                let used = obj(&lb["listeners"])
                    .values()
                    .any(|l| l["defaultBackendSetName"] == set_name.as_str());
                if used {
                    return Err(ocid::conflict(format!(
                        "Backend set {set_name} is used by a listener"
                    )));
                }
                if let Some(m) = lb["backendSets"].as_object_mut() {
                    m.remove(&set_name);
                }
                Ok(())
            }),
            "CreateBackend" | "UpdateBackend" | "DeleteBackend" => {
                self.modify(ctx, input, op, |lb| {
                    let set = named(&lb["backendSets"], &set_name, "BackendSet", &lb_id)?.clone();
                    let mut backends = set["backends"].as_array().cloned().unwrap_or_default();
                    let name = match op {
                        "CreateBackend" => backend(&input.body)["name"].clone(),
                        _ => json!(input.param("backendName").unwrap_or_default()),
                    };
                    let pos = backends.iter().position(|b| b["name"] == name);
                    match (op, pos) {
                        ("CreateBackend", Some(_)) => {
                            return Err(ocid::conflict(format!("Backend {name} already exists")))
                        }
                        ("CreateBackend", None) => backends.push(backend(&input.body)),
                        (_, None) => return Err(ocid::not_found("Backend", &name.to_string())),
                        ("UpdateBackend", Some(i)) => {
                            for (k, v) in obj(&input.body) {
                                backends[i][k.as_str()] = v;
                            }
                        }
                        (_, Some(i)) => {
                            backends.remove(i);
                        }
                    }
                    lb["backendSets"][set_name.as_str()]["backends"] = json!(backends);
                    Ok(())
                })
            }
            "ListBackends" | "GetBackend" => {
                let lb = self.lb(ctx, input)?;
                let set = named(&lb["backendSets"], &set_name, "BackendSet", &lb_id)?;
                let backends = set["backends"].as_array().cloned().unwrap_or_default();
                if op == "ListBackends" {
                    return Ok(OpOutput::json(Value::Array(backends)));
                }
                let name = input.param("backendName").unwrap_or_default();
                backends
                    .into_iter()
                    .find(|b| b["name"] == name)
                    .map(OpOutput::json)
                    .ok_or_else(|| ocid::not_found("Backend", name))
            }
            "CreateListener" | "UpdateListener" | "DeleteListener" => {
                self.modify(ctx, input, op, |lb| {
                    let name = match op {
                        "CreateListener" => input.body["name"].as_str().unwrap_or_default(),
                        _ => input.param("listenerName").unwrap_or_default(),
                    }
                    .to_string();
                    let exists = !lb["listeners"][name.as_str()].is_null();
                    match (op, exists) {
                        ("CreateListener", true) => {
                            return Err(ocid::conflict(format!("Listener {name} already exists")))
                        }
                        ("CreateListener", false) | ("UpdateListener", true) => {
                            let set = input.body["defaultBackendSetName"]
                                .as_str()
                                .unwrap_or_default();
                            named(&lb["backendSets"], set, "BackendSet", &lb_id)?;
                            let mut l = listener(&input.body);
                            l["name"] = json!(name);
                            lb["listeners"][name.as_str()] = l;
                        }
                        (_, false) => return Err(ocid::not_found("Listener", &name)),
                        _ => {
                            if let Some(m) = lb["listeners"].as_object_mut() {
                                m.remove(&name);
                            }
                        }
                    }
                    Ok(())
                })
            }
            _ => self.part(ctx, op, input),
        }
    }

    fn part(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let Some((verb, rest)) = ["Create", "Get", "List", "Update", "Delete"]
            .iter()
            .find_map(|v| op.strip_prefix(v).map(|r| (*v, r)))
        else {
            return Err(CloudError::not_implemented("loadbalancer", op));
        };
        let noun = match verb {
            "List" if rest == "RoutingPolicies" => "RoutingPolicy",
            "List" => rest.strip_suffix('s').unwrap_or(rest),
            _ => rest,
        };
        let Some(&(noun, field, key, param, used_by)) = PARTS.iter().find(|p| p.0 == noun) else {
            return Err(CloudError::not_implemented("loadbalancer", op));
        };
        let lb_id = input
            .param("loadBalancerId")
            .unwrap_or_default()
            .to_string();
        let name = match verb {
            "Create" => input.body[key].as_str().unwrap_or_default(),
            _ => input.param(param).unwrap_or_default(),
        }
        .to_string();
        match verb {
            "List" => {
                let lb = self.lb(ctx, input)?;
                Ok(OpOutput::json(Value::Array(
                    obj(&lb[field]).into_values().collect(),
                )))
            }
            "Get" => {
                let lb = self.lb(ctx, input)?;
                named(&lb[field], &name, noun, &lb_id).map(|v| OpOutput::json(v.clone()))
            }
            _ => self.modify(ctx, input, op, |lb| {
                let exists = !lb[field][name.as_str()].is_null();
                match (verb, exists) {
                    ("Create", true) => {
                        return Err(ocid::conflict(format!("{noun} {name} already exists")))
                    }
                    ("Create", false) => {
                        let mut v = obj(&input.body);
                        v.remove("privateKey");
                        v.remove("passphrase");
                        lb[field][name.as_str()] = Value::Object(v);
                    }
                    (_, false) => return Err(ocid::not_found(noun, &name)),
                    ("Update", true) => {
                        for (k, v) in obj(&input.body) {
                            lb[field][name.as_str()][k.as_str()] = v;
                        }
                        lb[field][name.as_str()][key] = json!(name);
                    }
                    _ => {
                        let used = !used_by.is_empty()
                            && obj(&lb["listeners"])
                                .values()
                                .any(|l| refers(l, used_by, &name));
                        if used {
                            return Err(ocid::conflict(format!(
                                "{noun} {name} is used by a listener"
                            )));
                        }
                        if let Some(m) = lb[field].as_object_mut() {
                            m.remove(&name);
                        }
                    }
                }
                Ok(())
            }),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for LoadBalancing {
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
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        self.handle(ctx, meta.name, &input)
    }
}
