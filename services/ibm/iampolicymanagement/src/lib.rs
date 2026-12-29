#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::access::{self, not_found};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const SYSTEM_ROLES: [&str; 4] = ["Viewer", "Operator", "Editor", "Administrator"];
const SERVICE_ROLES: [&str; 3] = ["Reader", "Writer", "Manager"];

/// The platform roles every service has, and the generic service roles, as `GET /v2/roles`
/// returns them.
fn roles(service: &str) -> Value {
    let role = |kind: &str, name: &str| {
        json!({"display_name": name, "description": format!("{name} role"),
            "crn": format!("crn:v1:bluemix:public:iam::::{kind}:{name}"), "actions": []})
    };
    let service_roles: Vec<Value> = if service.is_empty() {
        Vec::new()
    } else {
        SERVICE_ROLES
            .iter()
            .map(|r| role("serviceRole", r))
            .collect()
    };
    json!({
        "custom_roles": [],
        "service_roles": service_roles,
        "system_roles": SYSTEM_ROLES.iter().map(|r| role("role", r)).collect::<Vec<_>>(),
    })
}

/// The custom roles defined for a service, as `GET /v2/roles` lists them.
fn custom_roles(host: &Host, sb: &SandboxId, account: Option<&str>, service: &str) -> Vec<Value> {
    access::all(host, sb, "role")
        .into_iter()
        .filter(|r| account.is_none_or(|a| r["account_id"] == a))
        .filter(|r| service.is_empty() || r["service_name"] == service)
        .collect()
}

fn attrs_v2(attrs: &Value) -> Value {
    json!(attrs
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| json!({"key": a["name"], "operator": a.get("operator").filter(|o| !o.is_null()).cloned().unwrap_or(json!("stringEquals")), "value": a["value"]}))
        .collect::<Vec<_>>())
}

fn attrs_v1(attrs: &Value) -> Value {
    json!(attrs
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            let mut v = json!({"name": a["key"], "value": a["value"]});
            if a["operator"] != "stringEquals" && !a["operator"].is_null() {
                v["operator"] = a["operator"].clone();
            }
            v
        })
        .collect::<Vec<_>>())
}

/// A stored (v1-shaped) policy as `/v2/policies` returns it.
fn to_v2(p: &Value) -> Value {
    let mut v = json!({
        "id": p["id"], "type": p["type"], "description": p["description"],
        "subject": {"attributes": attrs_v2(&p["subjects"][0]["attributes"])},
        "control": {"grant": {"roles": p["roles"].as_array().into_iter().flatten().map(|r| json!({"role_id": r["role_id"]})).collect::<Vec<_>>()}},
        "resource": {"attributes": attrs_v2(&p["resources"][0]["attributes"]),
            "tags": p["resources"][0].get("tags").cloned().unwrap_or(json!([]))},
        "href": p["href"].as_str().map(|h| h.replace("/v1/policies/", "/v2/policies/")),
        "created_at": p["created_at"], "created_by_id": p["created_by_id"],
        "last_modified_at": p["last_modified_at"], "last_modified_by_id": p["last_modified_by_id"],
        "state": p["state"],
    });
    for k in ["rule", "pattern"] {
        if let Some(x) = p.get(k).filter(|x| !x.is_null()) {
            v[k] = x.clone();
        }
    }
    v
}

/// A `/v2/policies` request body in the v1 shape policies are stored in.
fn from_v2(b: &Value) -> Value {
    let mut resource = json!({"attributes": attrs_v1(&b["resource"]["attributes"])});
    if let Some(t) = b["resource"].get("tags").filter(|t| !t.is_null()) {
        resource["tags"] = t.clone();
    }
    json!({
        "type": b.get("type").cloned().unwrap_or(json!("access")),
        "description": b.get("description").cloned().unwrap_or(Value::Null),
        "subjects": [{"attributes": attrs_v1(&b["subject"]["attributes"])}],
        "roles": b["control"]["grant"]["roles"],
        "resources": [resource],
        "rule": b.get("rule").cloned().unwrap_or(Value::Null),
        "pattern": b.get("pattern").cloned().unwrap_or(Value::Null),
    })
}

pub struct PolicyManagement {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(PolicyManagement { host: host.clone() })
}

impl PolicyManagement {
    fn custom_role(
        &self,
        ctx: &RequestContext,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (h, sb) = (&self.host, &ctx.sandbox);
        let id = input.param("role_id").unwrap_or_default();
        let found = || access::get(h, sb, "role", id).ok_or_else(|| not_found("Role", id));
        if name == "get_role" {
            return Ok(OpOutput::json(found()?).with_header("etag", "1"));
        }
        if name == "delete_role" {
            found()?;
            access::delete(h, sb, "role", id);
            return Ok(OpOutput::empty(204));
        }
        let body = &input.body;
        let bad = |m: &str| CloudError::invalid(m.to_string()).with_code("invalid_body");
        let text = |v: &Value, k: &str| v[k].as_str().is_some_and(|s| !s.is_empty());
        let now = access::now(h);
        let mut role = if name == "create_role" {
            for k in ["name", "display_name", "account_id", "service_name"] {
                if !text(body, k) {
                    return Err(bad(
                        "name, display_name, account_id and service_name are required",
                    ));
                }
            }
            let (account, short) = (
                body["account_id"].as_str().unwrap_or_default(),
                body["name"].as_str().unwrap_or_default(),
            );
            if !short.starts_with(|c: char| c.is_ascii_uppercase())
                || !short.chars().all(|c| c.is_ascii_alphanumeric())
                || short.len() > 30
            {
                return Err(bad(
                    "name must start with a capital letter and be at most 30 letters and digits",
                ));
            }
            if custom_roles(h, sb, Some(account), "")
                .iter()
                .any(|r| r["name"] == short && r["service_name"] == body["service_name"])
            {
                return Err(CloudError::new(
                    mcle_sdk::error::ErrorKind::Conflict,
                    "A role with this name already exists.",
                )
                .with_code("role_conflict_error"));
            }
            let id = h.ids.uuid().to_string();
            json!({"id": id, "name": short, "account_id": account,
                "service_name": body["service_name"], "description": "",
                "crn": format!("crn:v1:bluemix:public:iam::a/{account}::customRole:{short}"),
                "href": format!("{}/v2/roles/{id}", ctx.public_base_url),
                "created_at": now, "created_by_id": ctx.principal.id})
        } else {
            found()?
        };
        for k in ["display_name", "description", "actions"] {
            if !body[k].is_null() {
                role[k] = body[k].clone();
            }
        }
        if !role["actions"].as_array().is_some_and(|a| {
            !a.is_empty() && a.iter().all(|x| x.as_str().is_some_and(|s| !s.is_empty()))
        }) {
            return Err(bad("actions must list at least one action"));
        }
        role["last_modified_at"] = json!(now);
        role["last_modified_by_id"] = json!(ctx.principal.id);
        let id = role["id"].as_str().unwrap_or_default().to_string();
        access::put(h, sb, "role", &id, &role)?;
        let status = if name == "create_role" { 201 } else { 200 };
        Ok(OpOutput::json_status(status, role).with_header("etag", "1"))
    }

    fn build(
        &self,
        ctx: &RequestContext,
        id: &str,
        created: Option<&Value>,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let field = |k: &str| input.body.get(k).cloned().unwrap_or(json!([]));
        if field("subjects").as_array().is_none_or(Vec::is_empty)
            || field("roles").as_array().is_none_or(Vec::is_empty)
        {
            return Err(
                CloudError::invalid("subjects and roles are required").with_code("invalid_body")
            );
        }
        let roles: Vec<Value> = field("roles")
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                let name = r["role_id"]
                    .as_str()
                    .unwrap_or_default()
                    .rsplit(':')
                    .next()
                    .unwrap_or_default()
                    .to_string();
                json!({"role_id": r["role_id"], "display_name": name})
            })
            .collect();
        let now = access::now(&self.host);
        Ok(json!({
            "id": id,
            "type": input.body.get("type").cloned().unwrap_or(json!("access")),
            "description": input.body.get("description").cloned().unwrap_or(Value::Null),
            "subjects": field("subjects"),
            "roles": roles,
            "resources": field("resources"),
            "href": format!("{}/v1/policies/{id}", ctx.public_base_url),
            "created_at": created.and_then(|c| c.get("created_at")).cloned().unwrap_or(json!(now)),
            "created_by_id": created.and_then(|c| c.get("created_by_id")).cloned().unwrap_or(json!(ctx.principal.id)),
            "last_modified_at": now,
            "last_modified_by_id": ctx.principal.id,
            "state": "active",
        }))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for PolicyManagement {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let (h, sb) = (&self.host, &ctx.sandbox);
        let id = input.param("policy_id").unwrap_or_default().to_string();
        let current = || access::get(h, sb, "policy", &id).ok_or_else(|| not_found("Policy", &id));
        Ok(match meta.name {
            "create_policy" => {
                let id = h.ids.uuid().to_string();
                let p = self.build(ctx, &id, None, &input)?;
                access::put(h, sb, "policy", &id, &p)?;
                OpOutput::json_status(201, p)
            }
            "list_policies" => {
                let account = input.query("account_id");
                let policies: Vec<Value> = access::all(h, sb, "policy")
                    .into_iter()
                    .filter(|p| {
                        account.is_none_or(|a| {
                            p["resources"].as_array().into_iter().flatten().any(|r| {
                                r["attributes"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .any(|x| x["name"] == "accountId" && x["value"] == a)
                            })
                        })
                    })
                    .collect();
                OpOutput::json(json!({ "policies": policies }))
            }
            "get_policy" => OpOutput::json(current()?).with_header("etag", "1"),
            "replace_policy" => {
                let old = current()?;
                let p = self.build(ctx, &id, Some(&old), &input)?;
                access::put(h, sb, "policy", &id, &p)?;
                OpOutput::json(p)
            }
            "create_v2_policy" | "replace_v2_policy" => {
                let v1 = OpInput {
                    body: from_v2(&input.body),
                    ..input.clone()
                };
                let (id, old) = match meta.name {
                    "create_v2_policy" => (h.ids.uuid().to_string(), None),
                    _ => (id.clone(), Some(current()?)),
                };
                let mut p = self.build(ctx, &id, old.as_ref(), &v1)?;
                for k in ["rule", "pattern"] {
                    p[k] = v1.body[k].clone();
                }
                access::put(h, sb, "policy", &id, &p)?;
                OpOutput::json_status(if old.is_none() { 201 } else { 200 }, to_v2(&p))
            }
            "get_v2_policy" => OpOutput::json(to_v2(&current()?)).with_header("etag", "1"),
            "list_v2_policies" => OpOutput::json(json!({
                "policies": access::all(h, sb, "policy").iter().map(to_v2).collect::<Vec<_>>()
            })),
            "delete_v2_policy" => {
                current()?;
                access::delete(h, sb, "policy", &id);
                OpOutput::empty(204)
            }
            "list_roles" => {
                let service = input.query("service_name").unwrap_or_default();
                let mut out = roles(service);
                if let Some(account) = input.query("account_id") {
                    out["custom_roles"] = json!(custom_roles(h, sb, Some(account), service));
                }
                OpOutput::json(out)
            }
            n @ ("create_role" | "get_role" | "replace_role" | "delete_role") => {
                return self.custom_role(ctx, n, &input)
            }
            "delete_policy" => {
                current()?;
                access::delete(h, sb, "policy", &id);
                OpOutput::empty(204)
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}
