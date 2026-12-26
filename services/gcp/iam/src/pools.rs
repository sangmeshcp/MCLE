//! Workload identity pools and providers. Token exchange applies them (`gcp::identity`).

use crate::{error, failed_precondition, not_found, Iam};
use mcle_cloud_gcp::{identity, query, ts};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Map, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

const RETENTION: Duration = Duration::days(30);
const TYPE: &str = "type.googleapis.com/google.iam.v1.WorkloadIdentityPool";
const CONFIGS: &[&str] = &["oidc", "aws", "saml", "x509"];

fn invalid(message: impl Into<String>) -> CloudError {
    error(ErrorKind::InvalidArgument, "INVALID_ARGUMENT", message)
}

fn check_id(id: &str) -> Result<(), CloudError> {
    let fine = (4..=32).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with("gcp-");
    fine.then_some(()).ok_or_else(|| {
        invalid(format!(
            "Id {id:?} must be 4-32 characters of [a-z0-9-] and not start with gcp-."
        ))
    })
}

fn check_common(body: &Value) -> Result<(), CloudError> {
    for (field, max) in [("displayName", 32), ("description", 256)] {
        if body[field]
            .as_str()
            .is_some_and(|v| v.chars().count() > max)
        {
            return Err(invalid(format!("{field} cannot exceed {max} characters.")));
        }
    }
    Ok(())
}

fn check_provider(provider: &Value) -> Result<(), CloudError> {
    check_common(provider)?;
    let configured: Vec<&&str> = CONFIGS
        .iter()
        .filter(|c| provider.get(**c).is_some())
        .collect();
    let [kind] = configured.as_slice() else {
        return Err(invalid(
            "Exactly one of oidc, aws, saml and x509 must be set.",
        ));
    };
    if **kind == "oidc" {
        if !provider["oidc"]["issuerUri"]
            .as_str()
            .is_some_and(|u| u.starts_with("https://"))
        {
            return Err(invalid("oidc.issuerUri must be an https URL."));
        }
        if provider["attributeMapping"]["google.subject"]
            .as_str()
            .is_none()
        {
            return Err(invalid("attributeMapping must map google.subject."));
        }
    }
    if **kind == "aws" && provider["aws"]["accountId"].as_str().is_none() {
        return Err(invalid("aws.accountId is required."));
    }
    Ok(())
}

impl Iam {
    /// The stored resource, unless it was deleted long enough ago to be gone.
    fn stored(&self, ctx: &RequestContext, name: &str) -> Option<Value> {
        identity::pools(&self.host)
            .get(&ctx.sandbox, name)
            .filter(|r| {
                r["expireTime"]
                    .as_str()
                    .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
                    .is_none_or(|t| self.host.clock.now() < t)
            })
    }

    fn pool_resource(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.stored(ctx, name)
            .ok_or_else(|| not_found(format!("Requested entity was not found: {name}")))
    }

    fn done(
        &self,
        ctx: &RequestContext,
        resource: &Value,
        provider: bool,
    ) -> Result<Value, CloudError> {
        let name = format!(
            "{}/operations/{}",
            resource["name"].as_str().unwrap_or_default(),
            self.host.ids.hex(20)
        );
        let kind = if provider { "Provider" } else { "" };
        let mut response = resource.clone();
        response["@type"] = json!(format!("{TYPE}{kind}"));
        let op = json!({"name": name, "done": true, "response": response});
        identity::pools(&self.host).put(&ctx.sandbox, &name, &op)?;
        Ok(op)
    }

    pub(crate) fn pool_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        const PREFIX: &str = "projects.locations.workloadIdentityPools.";
        let rest = op.trim_start_matches(PREFIX);
        let provider = rest.starts_with("providers.");
        let verb = rest.trim_start_matches("providers.");
        let location = input.param("locationsId").unwrap_or_default();
        if location != "global" {
            return Err(invalid("The only supported location is global."));
        }
        let pools = format!(
            "projects/{}/locations/{location}/workloadIdentityPools",
            input.param("projectsId").unwrap_or_default()
        );
        let pool_id = input.param("workloadIdentityPoolsId").unwrap_or_default();
        let collection = if provider {
            format!("{pools}/{pool_id}/providers")
        } else {
            pools.clone()
        };
        let parent = if provider {
            Some(self.pool_resource(ctx, &format!("{pools}/{pool_id}"))?)
        } else {
            None
        };
        let store = identity::pools(&self.host);
        let id_param = if provider {
            "providersId"
        } else {
            "workloadIdentityPoolsId"
        };
        let name = format!("{collection}/{}", input.param(id_param).unwrap_or_default());
        match verb {
            "create" => {
                if parent.is_some_and(|p| p["state"] != "ACTIVE") {
                    return Err(failed_precondition(
                        "The workload identity pool is deleted.",
                    ));
                }
                let q = if provider {
                    "workloadIdentityPoolProviderId"
                } else {
                    "workloadIdentityPoolId"
                };
                let id = query(input, q).ok_or_else(|| invalid(format!("{q} is required.")))?;
                let name = format!("{collection}/{id}");
                if self.stored(ctx, &name).is_some() {
                    return Err(error(
                        ErrorKind::AlreadyExists,
                        "ALREADY_EXISTS",
                        "Requested entity already exists",
                    ));
                }
                check_id(id)?;
                let mut body: Map<String, Value> =
                    input.body.as_object().cloned().unwrap_or_default();
                for output in ["name", "state", "expireTime"] {
                    body.remove(output);
                }
                body.insert("name".into(), json!(name));
                body.insert("state".into(), json!("ACTIVE"));
                if !provider {
                    body.entry("mode").or_insert(json!("FEDERATION_ONLY"));
                }
                let resource = Value::Object(body);
                if provider {
                    check_provider(&resource)?;
                } else {
                    check_common(&resource)?;
                }
                store.put(&ctx.sandbox, &name, &resource)?;
                self.done(ctx, &resource, provider)
            }
            "list" => {
                let deleted = query(input, "showDeleted") == Some("true");
                let items: Vec<Value> = store
                    .list(&ctx.sandbox, &format!("{collection}/"))
                    .into_iter()
                    .filter(|(k, _)| !k[collection.len() + 1..].contains('/'))
                    .filter_map(|(k, _)| self.stored(ctx, &k))
                    .filter(|r| deleted || r["state"] == "ACTIVE")
                    .collect();
                let field = if provider {
                    "workloadIdentityPoolProviders"
                } else {
                    "workloadIdentityPools"
                };
                crate::page(input, field, items, 50)
            }
            "operations.get" => {
                let op = format!(
                    "{name}/operations/{}",
                    input.param("operationsId").unwrap_or_default()
                );
                self.pool_resource(ctx, &op)
            }
            "get" => self.pool_resource(ctx, &name),
            "patch" => {
                let mut resource = self.pool_resource(ctx, &name)?;
                if resource["state"] != "ACTIVE" {
                    return Err(failed_precondition(format!("{name} is deleted.")));
                }
                let mask =
                    query(input, "updateMask").ok_or_else(|| invalid("updateMask is required."))?;
                for field in mask.split(',').map(str::trim) {
                    let field = camel(field);
                    let (top, nested) = field.split_once('.').unwrap_or((&field, ""));
                    let allowed = matches!(top, "displayName" | "description" | "disabled")
                        || (provider
                            && (matches!(top, "attributeMapping" | "attributeCondition")
                                || CONFIGS.contains(&top)));
                    if !allowed {
                        return Err(invalid(format!("Field {field} cannot be updated.")));
                    }
                    let (value, slot) = if nested.is_empty() || top == "attributeMapping" {
                        (input.body.get(top), resource.as_object_mut())
                    } else {
                        (
                            input.body.get(top).and_then(|v| v.get(nested)),
                            resource.get_mut(top).and_then(Value::as_object_mut),
                        )
                    };
                    let key = if nested.is_empty() || top == "attributeMapping" {
                        top
                    } else {
                        nested
                    };
                    if let Some(slot) = slot {
                        match value {
                            Some(v) => slot.insert(key.into(), v.clone()),
                            None => slot.remove(key),
                        };
                    }
                }
                if provider {
                    check_provider(&resource)?;
                } else {
                    check_common(&resource)?;
                }
                store.put(&ctx.sandbox, &name, &resource)?;
                self.done(ctx, &resource, provider)
            }
            "delete" | "undelete" => {
                let mut resource = self.pool_resource(ctx, &name)?;
                let deleting = verb == "delete";
                if deleting == (resource["state"] == "DELETED") {
                    return Err(failed_precondition(format!(
                        "{name} is {} deleted.",
                        if deleting { "already" } else { "not" }
                    )));
                }
                if deleting {
                    resource["state"] = json!("DELETED");
                    resource["expireTime"] = json!(ts(self.host.clock.now() + RETENTION));
                } else if let Some(o) = resource.as_object_mut() {
                    o.insert("state".into(), json!("ACTIVE"));
                    o.remove("expireTime");
                }
                store.put(&ctx.sandbox, &name, &resource)?;
                self.done(ctx, &resource, provider)
            }
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }
}

/// Update masks may spell fields in snake case.
fn camel(field: &str) -> String {
    let mut up = false;
    field
        .chars()
        .filter_map(|c| {
            if c == '_' {
                up = true;
                None
            } else if std::mem::take(&mut up) {
                Some(c.to_ascii_uppercase())
            } else {
                Some(c)
            }
        })
        .collect()
}
