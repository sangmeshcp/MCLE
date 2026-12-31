#![forbid(unsafe_code)]

mod credentials;
mod extra;
#[path = "../gen/mod.rs"]
pub mod gen;
mod tenancy;

use mcle_cloud_oci::{identity, statement, DEFAULT_TENANCY};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

pub struct Identity {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Identity { host: host.clone() })
}

/// (kind, OCID type, path id param, name must be unique in the tenancy)
fn kind_of(op: &str) -> (&'static str, &'static str, &'static str, bool) {
    let noun = op
        .trim_start_matches("Create")
        .trim_start_matches("Get")
        .trim_start_matches("List")
        .trim_start_matches("Update")
        .trim_start_matches("Delete");
    match noun {
        "Compartment" | "Compartments" => ("compartment", "compartment", "compartmentId", false),
        "User" | "Users" => ("user", "user", "userId", true),
        "Group" | "Groups" => ("group", "group", "groupId", true),
        "DynamicGroup" | "DynamicGroups" => {
            ("dynamicGroup", "dynamicgroup", "dynamicGroupId", true)
        }
        "Policy" | "Policies" => ("policy", "policy", "policyId", true),
        _ => (
            "membership",
            "groupmembership",
            "userGroupMembershipId",
            false,
        ),
    }
}

pub(crate) fn not_found(what: &str, id: &str) -> CloudError {
    CloudError::new(
        ErrorKind::NotFound,
        format!(
            "Either the {what} with id {id} does not exist or you are not authorized to access it."
        ),
    )
    .with_code("NotAuthorizedOrNotFound")
}

/// A statement MCLE could not enforce is refused, never stored.
fn check_statements(body: &Value) -> Result<(), CloudError> {
    let Some(statements) = body.get("statements") else {
        return Ok(());
    };
    let refused = |why: String| CloudError::invalid(why).with_code("InvalidParameter");
    for s in statements
        .as_array()
        .ok_or_else(|| refused("statements must be a list".into()))?
    {
        let text = s
            .as_str()
            .ok_or_else(|| refused("a statement must be a string".into()))?;
        statement::parse(text).map_err(|e| refused(e.to_string()))?;
    }
    Ok(())
}

pub(crate) fn one(v: Value) -> OpOutput {
    let e = etag(&v);
    OpOutput::json(v).with_header("etag", e)
}

fn etag(v: &Value) -> String {
    v.get("timeModified")
        .or(v.get("timeCreated"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

impl Identity {
    fn tenancy(ctx: &RequestContext) -> String {
        match &ctx.scope {
            Scope::Oci { tenancy, .. } => tenancy.clone(),
            _ => DEFAULT_TENANCY.into(),
        }
    }

    fn get(&self, ctx: &RequestContext, kind: &str, id: &str) -> Result<Value, CloudError> {
        identity::store(&self.host)
            .get(&ctx.sandbox, &format!("{kind}/{id}"))
            .ok_or_else(|| not_found(kind, id))
    }

    fn put(&self, ctx: &RequestContext, kind: &str, v: &Value) -> Result<(), CloudError> {
        let id = v["id"].as_str().unwrap_or_default();
        identity::store(&self.host).put(&ctx.sandbox, &format!("{kind}/{id}"), v)
    }

    fn create(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let (kind, ocid, _, unique) = kind_of(op);
        let mut body: Map<String, Value> = input.body.as_object().cloned().unwrap_or_default();
        let tenancy = Self::tenancy(ctx);
        if kind == "membership" {
            for k in ["userId", "groupId"] {
                let id = body
                    .get(k)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                self.get(ctx, if k == "userId" { "user" } else { "group" }, &id)?;
            }
            let dup = identity::all(&self.host, &ctx.sandbox, "membership")
                .into_iter()
                .any(|m| m["userId"] == body["userId"] && m["groupId"] == body["groupId"]);
            if dup {
                return Err(CloudError::new(
                    ErrorKind::Conflict,
                    "The user is already a member of the group.",
                )
                .with_code("Conflict"));
            }
            body.insert("compartmentId".into(), json!(tenancy));
        } else {
            let name = body
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if name.is_empty() {
                return Err(CloudError::invalid("name is required").with_code("InvalidParameter"));
            }
            if unique
                && identity::all(&self.host, &ctx.sandbox, kind)
                    .iter()
                    .any(|r| r["name"] == name.as_str())
            {
                return Err(CloudError::new(
                    ErrorKind::Conflict,
                    format!("A {kind} named '{name}' already exists."),
                )
                .with_code("Conflict"));
            }
            // Compartments keep their parent, and policies the compartment they are attached to;
            // everything else lives in the tenancy.
            let parent = body
                .get("compartmentId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !matches!(kind, "compartment" | "policy") || parent.is_empty() {
                body.insert("compartmentId".into(), json!(tenancy));
            }
        }
        let now = self.host.clock.now().format(&Rfc3339).unwrap_or_default();
        body.insert(
            "id".into(),
            json!(format!("ocid1.{ocid}.oc1..{}", self.host.ids.hex(60))),
        );
        body.insert("lifecycleState".into(), json!("ACTIVE"));
        body.insert("timeCreated".into(), json!(now));
        match kind {
            "membership" => {}
            "user" => {
                body.entry("isMfaActivated").or_insert(json!(false));
                body.entry("email").or_insert(Value::Null);
            }
            "policy" => {
                body.entry("versionDate").or_insert(Value::Null);
            }
            "compartment" => {
                body.insert("isAccessible".into(), json!(true));
            }
            _ => {}
        }
        if kind != "membership" {
            body.entry("freeformTags").or_insert(json!({}));
            body.entry("definedTags").or_insert(json!({}));
        }
        let v = Value::Object(body);
        self.put(ctx, kind, &v)?;
        Ok(v)
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Identity {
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
        let name = meta.name;
        if let Some(out) = self.extra_op(ctx, name, &input) {
            return out;
        }
        if let Some(out) = self.tenancy_op(ctx, name, &input) {
            return out;
        }
        if let Some(out) = self.credential_op(ctx, name, &input) {
            return out;
        }
        let (kind, _, id_param, _) = kind_of(
            if name == "AddUserToGroup"
                || name.contains("Membership")
                || name == "RemoveUserFromGroup"
            {
                "Membership"
            } else {
                name
            },
        );
        let id = input.param(id_param).unwrap_or_default().to_string();
        Ok(match name {
            n if n.starts_with("Create") || n == "AddUserToGroup" => {
                if kind == "policy" {
                    check_statements(&input.body)?;
                }
                one(self.create(ctx, n, &input)?)
            }
            n if n.starts_with("Get") => one(self.get(ctx, kind, &id)?),
            n if n.starts_with("List") => {
                let compartment = input.query("compartmentId").unwrap_or_default();
                let items: Vec<Value> = identity::all(&self.host, &ctx.sandbox, kind)
                    .into_iter()
                    .filter(|r| r["compartmentId"] == compartment)
                    .filter(|r| {
                        ["userId", "groupId"]
                            .iter()
                            .all(|k| input.query(k).is_none_or(|q| r[*k] == q))
                    })
                    .collect();
                OpOutput::json(Value::Array(items))
            }
            n if n.starts_with("Update") => {
                let mut current = self.get(ctx, kind, &id)?;
                if kind == "policy" {
                    check_statements(&input.body)?;
                }
                if let (Some(dst), Some(src)) = (current.as_object_mut(), input.body.as_object()) {
                    for (k, v) in src {
                        dst.insert(k.clone(), v.clone());
                    }
                    dst.insert(
                        "timeModified".into(),
                        json!(self.host.clock.now().format(&Rfc3339).unwrap_or_default()),
                    );
                }
                self.put(ctx, kind, &current)?;
                one(current)
            }
            _ => {
                self.get(ctx, kind, &id)?;
                if kind == "group"
                    && identity::all(&self.host, &ctx.sandbox, "membership")
                        .iter()
                        .any(|m| m["groupId"] == id.as_str())
                {
                    return Err(CloudError::new(
                        ErrorKind::Conflict,
                        "The group still has members.",
                    )
                    .with_code("Conflict"));
                }
                identity::store(&self.host).delete(&ctx.sandbox, &format!("{kind}/{id}"));
                OpOutput::empty(204)
            }
        })
    }
}
