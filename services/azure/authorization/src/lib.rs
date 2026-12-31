#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::rbac;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

const ASSIGNMENT_TYPE: &str = "Microsoft.Authorization/roleAssignments";
const DENY_TYPE: &str = "Microsoft.Authorization/denyAssignments";

pub struct Authorization {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Authorization { host: host.clone() })
}

fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

/// The request's scope (`/subscriptions/…`), from the greedy `scope` parameter or the
/// subscription/resource-group parameters.
fn scope_of(input: &OpInput) -> String {
    if let Some(s) = input.param("scope") {
        return format!("/{}", s.trim_matches('/'));
    }
    match (
        input.param("subscriptionId"),
        input.param("resourceGroupName"),
    ) {
        (Some(s), Some(rg)) => format!("/subscriptions/{s}/resourceGroups/{rg}"),
        (Some(s), None) => format!("/subscriptions/{s}"),
        _ => "/".into(),
    }
}

fn assignment_id(scope: &str, name: &str) -> String {
    format!(
        "{}/providers/Microsoft.Authorization/roleAssignments/{name}",
        scope.trim_end_matches('/')
    )
}

fn deny_id(scope: &str, name: &str) -> String {
    format!(
        "{}/providers/Microsoft.Authorization/denyAssignments/{name}",
        scope.trim_end_matches('/')
    )
}

fn key(id: &str) -> String {
    id.to_ascii_lowercase()
}

/// `$filter` support: `atScope()`, `principalId eq '…'`, `roleName eq '…'`, `assignedTo('…')`.
fn filter_value<'a>(filter: &'a str, field: &str) -> Option<&'a str> {
    let i = filter.find(field)?;
    let rest = &filter[i + field.len()..];
    let start = rest.find('\'')? + 1;
    let end = rest[start..].find('\'')? + start;
    Some(&rest[start..end])
}

impl Authorization {
    fn now(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    fn list_assignments(&self, ctx: &RequestContext, scope: &str, input: &OpInput) -> Value {
        let filter = input.query("$filter").unwrap_or("");
        let at_scope = filter.contains("atScope()");
        let principal =
            filter_value(filter, "principalId eq").or_else(|| filter_value(filter, "assignedTo("));
        let items: Vec<Value> = rbac::assignments(&self.host)
            .list(&ctx.sandbox, "")
            .into_iter()
            .map(|(_, a)| a)
            .filter(|a| {
                let s = a
                    .pointer("/properties/scope")
                    .and_then(Value::as_str)
                    .unwrap_or("/");
                let above = rbac::contains(s, scope);
                (above || (!at_scope && rbac::contains(scope, s)))
                    && principal.is_none_or(|p| {
                        a.pointer("/properties/principalId")
                            .and_then(Value::as_str)
                            .is_some_and(|x| x.eq_ignore_ascii_case(p))
                    })
            })
            .collect();
        json!({ "value": items })
    }

    fn create_assignment(
        &self,
        ctx: &RequestContext,
        scope: &str,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let props = input.body.get("properties").cloned().unwrap_or(Value::Null);
        let role_id = props
            .get("roleDefinitionId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let principal = props
            .get("principalId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if principal.is_empty() {
            return Err(err(
                ErrorKind::InvalidArgument,
                "InvalidPrincipalId",
                "A valid principal ID must be provided for role assignment.",
            ));
        }
        let guid = role_id.rsplit('/').next().unwrap_or_default();
        if rbac::definition(&self.host, &ctx.sandbox, guid).is_none() {
            return Err(err(
                ErrorKind::InvalidArgument,
                "RoleDefinitionDoesNotExist",
                format!("The specified role definition with ID '{guid}' does not exist."),
            ));
        }
        let id = assignment_id(scope, name);
        let store = rbac::assignments(&self.host);
        let same = |a: &Value| {
            a.pointer("/properties/principalId")
                .and_then(Value::as_str)
                .is_some_and(|x| x.eq_ignore_ascii_case(principal))
                && a.pointer("/properties/roleDefinitionId")
                    .and_then(Value::as_str)
                    .is_some_and(|x| x.eq_ignore_ascii_case(role_id))
        };
        if let Some(existing) = store.get(&ctx.sandbox, &key(&id)) {
            if same(&existing) {
                return Ok(OpOutput::json_status(201, existing));
            }
            return Err(err(
                ErrorKind::Conflict,
                "RoleAssignmentUpdateNotPermitted",
                "Tenant ID, application ID, principal ID, and scope are not allowed to be updated.",
            ));
        }
        let duplicate = store.list(&ctx.sandbox, "").into_iter().any(|(_, a)| {
            same(&a)
                && a.pointer("/properties/scope")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.eq_ignore_ascii_case(scope))
        });
        if duplicate {
            return Err(err(
                ErrorKind::Conflict,
                "RoleAssignmentExists",
                "The role assignment already exists.",
            ));
        }
        let now = self.now();
        let doc = json!({
            "properties": {
                "roleDefinitionId": role_id,
                "principalId": principal,
                "principalType": props.get("principalType").cloned().unwrap_or(json!("ServicePrincipal")),
                "scope": scope,
                "condition": props.get("condition").cloned().unwrap_or(Value::Null),
                "conditionVersion": props.get("conditionVersion").cloned().unwrap_or(Value::Null),
                "description": props.get("description").cloned().unwrap_or(Value::Null),
                "createdOn": now, "updatedOn": now,
                "createdBy": ctx.principal.id, "updatedBy": ctx.principal.id,
                "delegatedManagedIdentityResourceId": Value::Null,
            },
            "id": id, "type": ASSIGNMENT_TYPE, "name": name,
        });
        store.put(&ctx.sandbox, &key(&id), &doc)?;
        Ok(OpOutput::json_status(201, doc))
    }

    fn list_denies(&self, ctx: &RequestContext, scope: &str, input: &OpInput) -> Value {
        let filter = input.query("$filter").unwrap_or("");
        let at_scope = filter.contains("atScope()");
        let name = filter_value(filter, "denyAssignmentName eq");
        let principal = filter_value(filter, "principalId eq");
        let items: Vec<Value> = rbac::deny_assignments(&self.host)
            .list(&ctx.sandbox, "")
            .into_iter()
            .map(|(_, d)| d)
            .filter(|d| {
                let p = &d["properties"];
                let s = p["scope"].as_str().unwrap_or("/");
                (rbac::contains(s, scope) || (!at_scope && rbac::contains(scope, s)))
                    && name.is_none_or(|n| p["denyAssignmentName"].as_str() == Some(n))
                    && principal.is_none_or(|w| {
                        p["principals"].as_array().into_iter().flatten().any(|x| {
                            x["id"].as_str().is_some_and(|id| {
                                id.eq_ignore_ascii_case(w) || id == rbac::EVERYONE
                            })
                        })
                    })
            })
            .collect();
        json!({ "value": items })
    }

    fn create_deny(
        &self,
        ctx: &RequestContext,
        scope: &str,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut props = input
            .body
            .get("properties")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let has_principals = props["principals"]
            .as_array()
            .is_some_and(|a| !a.is_empty());
        let has_permissions = props["permissions"]
            .as_array()
            .is_some_and(|a| !a.is_empty());
        if !has_principals || !has_permissions {
            return Err(err(
                ErrorKind::InvalidArgument,
                "InvalidDenyAssignment",
                "A deny assignment needs at least one principal and one permission.",
            ));
        }
        let id = deny_id(scope, name);
        let store = rbac::deny_assignments(&self.host);
        let now = self.now();
        let created = store
            .get(&ctx.sandbox, &key(&id))
            .and_then(|d| d.pointer("/properties/createdOn").cloned())
            .unwrap_or_else(|| json!(now));
        props["scope"] = json!(scope);
        props["isSystemProtected"] = json!(false);
        props["createdOn"] = created;
        props["updatedOn"] = json!(now);
        props["createdBy"] = json!(ctx.principal.id);
        props["updatedBy"] = json!(ctx.principal.id);
        for k in ["denyAssignmentName", "description"] {
            if props.get(k).is_none() {
                props[k] = json!(if k == "denyAssignmentName" { name } else { "" });
            }
        }
        for perm in props["permissions"].as_array_mut().into_iter().flatten() {
            for k in ["actions", "notActions", "dataActions", "notDataActions"] {
                if perm.get(k).is_none() {
                    perm[k] = json!([]);
                }
            }
        }
        let doc = json!({ "id": id, "name": name, "type": DENY_TYPE, "properties": props });
        store.put(&ctx.sandbox, &key(&id), &doc)?;
        Ok(OpOutput::json_status(201, doc))
    }

    fn definitions_at(&self, ctx: &RequestContext, scope: &str) -> Vec<Value> {
        let mut out: Vec<Value> = rbac::built_in()
            .into_iter()
            .map(|(g, d)| rbac::definition_doc(scope, &g, &d))
            .collect();
        out.extend(
            rbac::definitions(&self.host)
                .list(&ctx.sandbox, "")
                .into_iter()
                .map(|(g, d)| rbac::definition_doc(scope, &g, &d)),
        );
        out
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Authorization {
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
        use gen::op::*;
        let scope = scope_of(&input);
        let sb = &ctx.sandbox;
        let not_found = |what: &str| {
            err(
                ErrorKind::NotFound,
                &format!("{what}NotFound"),
                format!("The {what} '{}' does not exist.", input.path),
            )
        };
        match op {
            DENY_ASSIGNMENTS_CREATE => {
                let name = input
                    .param("denyAssignmentId")
                    .unwrap_or_default()
                    .to_string();
                self.create_deny(ctx, &scope, &name, &input)
            }
            DENY_ASSIGNMENTS_GET | DENY_ASSIGNMENTS_GET_AT_TENANT => {
                let id = deny_id(&scope, input.param("denyAssignmentId").unwrap_or_default());
                rbac::deny_assignments(&self.host)
                    .get(sb, &key(&id))
                    .map(OpOutput::json)
                    .ok_or_else(|| not_found("DenyAssignment"))
            }
            DENY_ASSIGNMENTS_DELETE => {
                let id = deny_id(&scope, input.param("denyAssignmentId").unwrap_or_default());
                Ok(
                    match rbac::deny_assignments(&self.host).delete(sb, &key(&id)) {
                        Some(doc) => OpOutput::json(doc),
                        None => OpOutput::json_status(204, Value::Null),
                    },
                )
            }
            DENY_ASSIGNMENTS_LIST
            | DENY_ASSIGNMENTS_LIST_FOR_RESOURCE_GROUP
            | DENY_ASSIGNMENTS_LIST_FOR_RESOURCE
            | DENY_ASSIGNMENTS_LIST_FOR_SCOPE
            | DENY_ASSIGNMENTS_LIST_AT_TENANT => {
                let scope = match op {
                    DENY_ASSIGNMENTS_LIST_FOR_RESOURCE => input
                        .path
                        .split("/providers/Microsoft.Authorization/")
                        .next()
                        .unwrap_or("/")
                        .to_string(),
                    _ => scope,
                };
                Ok(OpOutput::json(self.list_denies(ctx, &scope, &input)))
            }
            ROLE_ASSIGNMENTS_CREATE | ROLE_ASSIGNMENTS_CREATE_AT_TENANT => {
                let name = input
                    .param("roleAssignmentName")
                    .unwrap_or_default()
                    .to_string();
                self.create_assignment(ctx, &scope, &name, &input)
            }
            ROLE_ASSIGNMENTS_GET | ROLE_ASSIGNMENTS_GET_AT_TENANT => {
                let id = assignment_id(
                    &scope,
                    input.param("roleAssignmentName").unwrap_or_default(),
                );
                rbac::assignments(&self.host)
                    .get(sb, &key(&id))
                    .map(OpOutput::json)
                    .ok_or_else(|| not_found("RoleAssignment"))
            }
            ROLE_ASSIGNMENTS_DELETE | ROLE_ASSIGNMENTS_DELETE_AT_TENANT => {
                let id = assignment_id(
                    &scope,
                    input.param("roleAssignmentName").unwrap_or_default(),
                );
                Ok(match rbac::assignments(&self.host).delete(sb, &key(&id)) {
                    Some(doc) => OpOutput::json(doc),
                    None => OpOutput::json_status(204, Value::Null),
                })
            }
            ROLE_ASSIGNMENTS_LIST_FOR_SCOPE
            | ROLE_ASSIGNMENTS_LIST_FOR_SUBSCRIPTION
            | ROLE_ASSIGNMENTS_LIST_FOR_RESOURCE_GROUP
            | ROLE_ASSIGNMENTS_LIST_AT_TENANT => {
                Ok(OpOutput::json(self.list_assignments(ctx, &scope, &input)))
            }
            ROLE_DEFINITIONS_GET | ROLE_DEFINITIONS_GET_AT_TENANT => {
                let guid = input.param("roleDefinitionId").unwrap_or_default();
                rbac::definition(&self.host, sb, guid)
                    .map(|d| {
                        OpOutput::json(rbac::definition_doc(&scope, &guid.to_ascii_lowercase(), &d))
                    })
                    .ok_or_else(|| not_found("RoleDefinition"))
            }
            ROLE_DEFINITIONS_LIST | ROLE_DEFINITIONS_LIST_AT_TENANT => {
                let filter = input.query("$filter").unwrap_or("");
                let name = filter_value(filter, "roleName eq");
                let items: Vec<Value> = self
                    .definitions_at(ctx, &scope)
                    .into_iter()
                    .filter(|d| {
                        name.is_none_or(|n| {
                            d.pointer("/properties/roleName").and_then(Value::as_str) == Some(n)
                        })
                    })
                    .collect();
                Ok(OpOutput::json(json!({ "value": items })))
            }
            ROLE_DEFINITIONS_CREATE_OR_UPDATE => {
                let guid = input
                    .param("roleDefinitionId")
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if rbac::built_in().iter().any(|(g, _)| *g == guid) {
                    return Err(err(
                        ErrorKind::AccessDenied,
                        "RoleDefinitionUpdateNotAllowed",
                        "Built-in roles cannot be modified.",
                    ));
                }
                let mut props = input
                    .body
                    .get("properties")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                props["type"] = json!("CustomRole");
                let now = self.now();
                props["updatedOn"] = json!(now);
                if props.get("createdOn").is_none() {
                    props["createdOn"] = json!(now);
                }
                let body = json!({ "properties": props });
                rbac::definitions(&self.host).put(sb, &guid, &body)?;
                Ok(OpOutput::json_status(
                    201,
                    rbac::definition_doc(&scope, &guid, &body),
                ))
            }
            ROLE_DEFINITIONS_DELETE => {
                let guid = input
                    .param("roleDefinitionId")
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                Ok(match rbac::definitions(&self.host).delete(sb, &guid) {
                    Some(d) => OpOutput::json(rbac::definition_doc(&scope, &guid, &d)),
                    None => OpOutput::json_status(204, Value::Null),
                })
            }
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }
}
