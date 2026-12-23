//! Service principals and app role assignments.

use crate::{bad, created, exists, flag, gen, internal, not_found, only, page, param, text};
use crate::{Call, Graph, Result};
use mcle_cloud_azure::apps::{self, Assignment, ServicePrincipal, GRAPH_APP_ID, GRAPH_ROLES};
use mcle_cloud_azure::tokens;
use mcle_sdk::{OpId, OpOutput};
use serde_json::{json, Value};

impl Graph {
    /// Microsoft Graph's own service principal, offering the permissions MCLE judges.
    fn graph_principal(tenant: &str) -> ServicePrincipal {
        ServicePrincipal {
            id: apps::graph_principal_id(),
            app_id: GRAPH_APP_ID.into(),
            tenant: tenant.into(),
            display_name: "Microsoft Graph".into(),
            account_enabled: true,
        }
    }

    fn all_principals(&self, call: &Call<'_>) -> Vec<ServicePrincipal> {
        let mut all = vec![Self::graph_principal(&call.tenant)];
        all.extend(
            apps::principals(&self.host)
                .list(&call.ctx.sandbox, "")
                .into_iter()
                .map(|p| p.1)
                .filter(|p| p.tenant == call.tenant),
        );
        all
    }

    fn principal(&self, call: &Call<'_>, id: &str) -> Result<ServicePrincipal> {
        self.all_principals(call)
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| not_found(id))
    }

    /// The app roles a resource's service principal offers.
    fn offered(&self, call: &Call<'_>, resource: &ServicePrincipal) -> Vec<Value> {
        if resource.app_id == GRAPH_APP_ID {
            return GRAPH_ROLES
                .iter()
                .map(|(value, id)| {
                    json!({"id": id, "value": value, "displayName": value,
                        "allowedMemberTypes": ["Application"], "isEnabled": true})
                })
                .collect();
        }
        apps::application(&self.host, &call.ctx.sandbox, &resource.app_id)
            .and_then(|a| a.settings["appRoles"].as_array().cloned())
            .unwrap_or_default()
    }

    fn principal_view(&self, call: &Call<'_>, p: &ServicePrincipal) -> Value {
        json!({"id": p.id, "appId": p.app_id, "displayName": p.display_name,
            "accountEnabled": p.account_enabled, "servicePrincipalType": "Application",
            "appOwnerOrganizationId": p.tenant, "appRoles": self.offered(call, p)})
    }

    /// Removes a service principal with every assignment to or from it.
    pub(crate) fn delete_principal(&self, call: &Call<'_>, id: &str) {
        let sb = &call.ctx.sandbox;
        apps::principals(&self.host).delete(sb, id);
        let store = apps::assignments(&self.host);
        for (key, a) in store.list(sb, "") {
            if a.principal_id == id || a.resource_id == id {
                store.delete(sb, &key);
            }
        }
    }

    fn assignment_view(&self, call: &Call<'_>, a: &Assignment) -> Value {
        let name = |id: &str| self.principal(call, id).map(|p| p.display_name).ok();
        json!({"id": a.id, "appRoleId": a.app_role_id, "principalId": a.principal_id,
            "resourceId": a.resource_id, "principalType": a.principal_type,
            "principalDisplayName": name(&a.principal_id),
            "resourceDisplayName": name(&a.resource_id)})
    }

    pub(crate) fn service_principals(&self, op: OpId, call: &Call<'_>) -> Option<Result<OpOutput>> {
        use gen::op::*;
        let ours = [
            SERVICE_PRINCIPALS_CREATE,
            SERVICE_PRINCIPALS_LIST,
            SERVICE_PRINCIPALS_GET,
            SERVICE_PRINCIPALS_UPDATE,
            SERVICE_PRINCIPALS_DELETE,
            APP_ROLE_ASSIGNMENTS_CREATE,
            APP_ROLE_ASSIGNMENTS_LIST,
            APP_ROLE_ASSIGNMENTS_DELETE,
        ];
        ours.contains(&op).then(|| self.principal_op(op, call))
    }

    fn principal_op(&self, op: OpId, call: &Call<'_>) -> Result<OpOutput> {
        use gen::op::*;
        let sb = &call.ctx.sandbox;
        let body = &call.input.body;
        let base = &call.ctx.public_base_url;
        if op == SERVICE_PRINCIPALS_CREATE {
            only(body, &["appId", "accountEnabled", "displayName"])?;
            let app_id = text(body, "appId")?;
            let app = apps::applications(&self.host, sb, &call.tenant)
                .into_iter()
                .find(|a| a.id == app_id)
                .ok_or_else(|| not_found(app_id))?;
            let principal = ServicePrincipal {
                id: tokens::object_id(&app.id),
                app_id: app.id.clone(),
                tenant: call.tenant.clone(),
                display_name: body["displayName"].as_str().unwrap_or(&app.name).into(),
                account_enabled: flag(body, "accountEnabled", true)?,
            };
            let fresh = apps::principals(&self.host)
                .insert_new(sb, &principal.id, &principal)
                .map_err(internal)?;
            if !fresh {
                return Err(exists(
                    "A service principal for the application already exists.",
                ));
            }
            return Ok(created(self.principal_view(call, &principal)));
        }
        if op == SERVICE_PRINCIPALS_LIST {
            let items = self
                .all_principals(call)
                .iter()
                .map(|p| self.principal_view(call, p))
                .collect();
            return page(call.input, base, "/v1.0/servicePrincipals", items).map(OpOutput::json);
        }
        let id = param(call.input, "id")?;
        let mut principal = self.principal(call, id)?;
        let store = apps::assignments(&self.host);
        match op {
            SERVICE_PRINCIPALS_GET => Ok(OpOutput::json(self.principal_view(call, &principal))),
            SERVICE_PRINCIPALS_UPDATE | SERVICE_PRINCIPALS_DELETE
                if principal.app_id == GRAPH_APP_ID =>
            {
                Err(bad(
                    "Microsoft Graph's service principal cannot be changed.",
                ))
            }
            SERVICE_PRINCIPALS_UPDATE => {
                only(body, &["accountEnabled", "displayName"])?;
                principal.account_enabled =
                    flag(body, "accountEnabled", principal.account_enabled)?;
                if !body["displayName"].is_null() {
                    principal.display_name = text(body, "displayName")?.into();
                }
                apps::principals(&self.host)
                    .put(sb, id, &principal)
                    .map_err(internal)?;
                Ok(OpOutput::empty(204))
            }
            SERVICE_PRINCIPALS_DELETE => {
                self.delete_principal(call, id);
                Ok(OpOutput::empty(204))
            }
            APP_ROLE_ASSIGNMENTS_CREATE => {
                only(body, &["principalId", "resourceId", "appRoleId"])?;
                if text(body, "principalId")? != id {
                    return Err(bad(
                        "principalId must be the service principal in the path.",
                    ));
                }
                let resource = self.principal(call, text(body, "resourceId")?)?;
                let role = text(body, "appRoleId")?;
                if !self.offered(call, &resource).iter().any(|r| {
                    r["id"] == role
                        && r["isEnabled"] != false
                        && r["allowedMemberTypes"]
                            .as_array()
                            .is_some_and(|t| t.iter().any(|t| t == "Application"))
                }) {
                    return Err(bad(if resource.app_id == GRAPH_APP_ID {
                        "MCLE cannot judge that Microsoft Graph permission, so it cannot be assigned."
                    } else {
                        "Permission being assigned was not found on the resource application."
                    }));
                }
                if store
                    .list(sb, &format!("{}/", resource.id))
                    .iter()
                    .any(|(_, a)| a.principal_id == id && a.app_role_id == role)
                {
                    return Err(exists(
                        "Permission being assigned already exists on the object.",
                    ));
                }
                let assignment = Assignment {
                    id: self.host.ids.uuid().to_string(),
                    app_role_id: role.into(),
                    principal_id: id.into(),
                    resource_id: resource.id.clone(),
                    principal_type: "ServicePrincipal".into(),
                };
                store
                    .put(
                        sb,
                        &format!("{}/{}", resource.id, assignment.id),
                        &assignment,
                    )
                    .map_err(internal)?;
                Ok(created(self.assignment_view(call, &assignment)))
            }
            APP_ROLE_ASSIGNMENTS_LIST => {
                let items = store
                    .list(sb, "")
                    .into_iter()
                    .filter(|(_, a)| a.principal_id == id)
                    .map(|(_, a)| self.assignment_view(call, &a))
                    .collect();
                let path = format!("/v1.0/servicePrincipals/{id}/appRoleAssignments");
                page(call.input, base, &path, items).map(OpOutput::json)
            }
            _ => {
                let assignment = param(call.input, "assignmentId")?;
                let (key, _) = store
                    .list(sb, "")
                    .into_iter()
                    .find(|(_, a)| a.id == assignment && a.principal_id == id)
                    .ok_or_else(|| not_found(assignment))?;
                store.delete(sb, &key);
                Ok(OpOutput::empty(204))
            }
        }
    }
}
