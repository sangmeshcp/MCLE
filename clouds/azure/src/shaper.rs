//! Generic ARM resources: the request path is the resource id, PUT replaces, PATCH merges.
//!
//! Hints (`[crud.resources.<ty>]`):
//! - `defaults`: JSON merged under the request body on create and replace (computed properties).
//! - `type`: the resource `type` when it differs from the path's (`Microsoft.Network/dnszones`).
//! - `no_tags`: the resource has no `tags` member.
//! - `no_location`: the resource has no `location` member.
//! - `create_status`: status of a creating PUT when the API only declares 200.
//! - `update_status`: status of a PUT or PATCH of an existing resource when the API does not
//!   declare 200.
//! - `delete_status`: status of a DELETE when the API does not declare 200.
//! - `async`: writes answer 202 with `Azure-AsyncOperation`, for APIs that only declare 202.

use mcle_sdk::crud::CrudResult;
use mcle_sdk::{
    CloudError, CloudId, CrudRecord, CrudResource, CrudShaper, CrudTarget, CrudVerb, Host,
    LroBehavior, OpInput, OpOutput, RequestContext,
};
use serde_json::{json, Map, Value};

pub struct AzureShaper {
    pub host: Host,
}

/// `/subscriptions/s/resourceGroups/rg/providers/Ns/type/name/child/name` without the query.
pub fn arm_id(path: &str) -> String {
    let p = path.split('?').next().unwrap_or(path);
    format!("/{}", p.trim_matches('/'))
}

/// Resource type from an ARM id or collection path (`Ns/type/child`).
pub fn arm_type(path: &str) -> String {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let Some(i) = segs
        .iter()
        .rposition(|s| s.eq_ignore_ascii_case("providers"))
    else {
        return String::new();
    };
    let rest = &segs[i + 1..];
    let mut out = rest.first().map(|s| s.to_string()).unwrap_or_default();
    for t in rest.iter().skip(1).step_by(2) {
        out.push('/');
        out.push_str(t);
    }
    out
}

/// Deep merge: objects merge recursively, everything else in `over` wins.
pub fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(slot) if slot.is_object() && v.is_object() => merge(slot, v),
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

/// [`merge`] for a PUT body over defaults: a null asks for the default, so it keeps one.
pub fn overlay(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(slot) if slot.is_object() && v.is_object() => overlay(slot, v),
                    Some(slot) if v.is_null() && !slot.is_null() => {}
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

fn not_found(res: &CrudResource, target: &CrudTarget) -> CloudError {
    let ty = res
        .hint("type")
        .map(String::from)
        .unwrap_or_else(|| arm_type(&target.id));
    CloudError::not_found(format!(
        "The Resource '{ty}/{}' was not found.",
        target.name
    ))
    .with_code("ResourceNotFound")
}

impl AzureShaper {
    fn claim(
        &self,
        ctx: &RequestContext,
        id: &str,
        body: &Value,
        previous: Option<&Value>,
    ) -> Result<(), CloudError> {
        let engine = mcle_engine_crud::CrudEngine::new(&self.host);
        crate::global_names::claim(&engine, &ctx.sandbox, id, body, previous)
    }

    fn build(
        &self,
        res: &CrudResource,
        target: &CrudTarget,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let mut body = Value::Object(Map::new());
        if let Some(d) = res.hint("defaults") {
            let d: Value = serde_json::from_str(d)
                .map_err(|e| CloudError::internal(format!("bad defaults hint: {e}")))?;
            merge(&mut body, &d);
        }
        overlay(&mut body, &input.body);
        let o = body
            .as_object_mut()
            .ok_or_else(|| CloudError::invalid("body must be an object"))?;
        let display = arm_id(&input.path);
        o.insert(
            "type".into(),
            Value::String(
                res.hint("type")
                    .map(String::from)
                    .unwrap_or_else(|| arm_type(&display)),
            ),
        );
        o.insert("id".into(), Value::String(display));
        o.insert("name".into(), Value::String(target.name.clone()));
        if res.hint("no_location").is_none() {
            if let Some(Value::String(l)) = o.get("location") {
                let norm = l.to_ascii_lowercase().replace(' ', "");
                o.insert("location".into(), Value::String(norm));
            }
        }
        if res.hint("no_tags").is_none() {
            o.entry("tags").or_insert_with(|| json!({}));
        }
        o.insert(
            "etag".into(),
            Value::String(format!("\"{}\"", self.host.ids.uuid())),
        );
        let props = o.entry("properties").or_insert_with(|| json!({}));
        if let Some(p) = props.as_object_mut() {
            p.insert(
                "provisioningState".into(),
                Value::String("Succeeded".into()),
            );
        }
        Ok(body)
    }
}

impl CrudShaper for AzureShaper {
    fn target(
        &self,
        ctx: &RequestContext,
        res: &CrudResource,
        verb: CrudVerb,
        input: &OpInput,
    ) -> Result<CrudTarget, CloudError> {
        if let Some(t) = res.hint("type") {
            adopt(
                &mcle_engine_crud::CrudEngine::new(&self.host),
                &ctx.sandbox,
                t,
                res.type_name,
            )?;
        }
        let display = arm_id(&input.path);
        let key = display.to_ascii_lowercase();
        let segs: Vec<&str> = key.split('/').filter(|s| !s.is_empty()).collect();
        if verb == CrudVerb::List {
            // Subscription-wide lists match every resource group; scoped lists their parent.
            let parent = if segs.get(2) == Some(&"providers") {
                format!("/{}/{}/", segs[0], segs.get(1).unwrap_or(&""))
            } else {
                format!("/{}/", segs[..segs.len().saturating_sub(1)].join("/"))
            };
            return Ok(CrudTarget {
                id: String::new(),
                name: String::new(),
                parent,
            });
        }
        let name = display.rsplit('/').next().unwrap_or_default().to_string();
        let parent = format!("/{}/", segs[..segs.len().saturating_sub(2)].join("/"));
        Ok(CrudTarget {
            id: key,
            name,
            parent,
        })
    }

    fn create_body(
        &self,
        ctx: &RequestContext,
        res: &CrudResource,
        target: &CrudTarget,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let body = self.build(res, target, input)?;
        self.claim(ctx, &arm_id(&input.path), &body, None)?;
        Ok(body)
    }

    fn update_body(
        &self,
        ctx: &RequestContext,
        res: &CrudResource,
        existing: &CrudRecord,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        if input.method.eq_ignore_ascii_case("PATCH") {
            let mut body = existing.body.clone();
            merge(&mut body, &input.body);
            if let (Some(t), Some(o)) = (input.body.get("tags"), body.as_object_mut()) {
                o.insert("tags".into(), t.clone());
            }
            self.claim(ctx, &arm_id(&input.path), &body, Some(&existing.body))?;
            return Ok(body);
        }
        let target = CrudTarget {
            id: existing.id.clone(),
            name: existing.name.clone(),
            parent: existing.parent.clone(),
        };
        let body = self.build(res, &target, input)?;
        self.claim(ctx, &arm_id(&input.path), &body, Some(&existing.body))?;
        Ok(body)
    }

    fn render(
        &self,
        ctx: &RequestContext,
        res: &CrudResource,
        verb: CrudVerb,
        result: CrudResult<'_>,
    ) -> Result<OpOutput, CloudError> {
        let behavior = match verb {
            CrudVerb::Upsert => LroBehavior::Create,
            CrudVerb::Update => LroBehavior::Update,
            CrudVerb::Delete => LroBehavior::Delete,
            _ => LroBehavior::None,
        };
        if res.hint("async").is_some() && behavior != LroBehavior::None {
            let (resource, mut out) = match &result {
                CrudResult::One { record, .. } => {
                    (Some(record.id.clone()), OpOutput::json(record.body.clone()))
                }
                CrudResult::Deleted(record) => (Some(record.id.clone()), OpOutput::empty(202)),
                CrudResult::Many(_) => (None, OpOutput::empty(202)),
            };
            let op = self.host.lro.start(
                &ctx.sandbox,
                CloudId::AZURE,
                behavior,
                resource,
                Value::Null,
            );
            out.status = 202;
            out.headers
                .extend(crate::lro_headers(&op, &ctx.public_base_url));
            return Ok(out);
        }
        Ok(match result {
            CrudResult::One { record, created } => {
                let mut out = OpOutput::json(record.body.clone());
                out.status = match (created, res.hint("create_status")) {
                    (true, Some(s)) => s.parse().unwrap_or(201),
                    (true, None) => 201,
                    (false, _) => res
                        .hint("update_status")
                        .filter(|_| behavior != LroBehavior::None)
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(200),
                };
                out
            }
            CrudResult::Many(recs) => OpOutput::json(json!({
                "value": recs.iter().map(|r| r.body.clone()).collect::<Vec<_>>()
            })),
            CrudResult::Deleted(_) => OpOutput::empty(
                res.hint("delete_status")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(200),
            ),
        })
    }

    fn not_found(&self, res: &CrudResource, target: &CrudTarget) -> CloudError {
        not_found(res, target)
    }
}

/// Records under the resource `id` (its children, grandchildren, …), any service.
pub fn descendants(
    engine: &mcle_engine_crud::CrudEngine,
    sb: &mcle_sdk::SandboxId,
    id: &str,
) -> Vec<CrudRecord> {
    engine.list_all_with_id_prefix(sb, &format!("{}/", id.to_ascii_lowercase()))
}

/// Deletes every record under the resource `id`.
pub fn delete_descendants(
    engine: &mcle_engine_crud::CrudEngine,
    sb: &mcle_sdk::SandboxId,
    id: &str,
) {
    for r in descendants(engine, sb, id) {
        engine.delete(sb, &r.resource_type, &r.id);
    }
}

/// Record type `arm` stores resources of types no service owns.
pub const GENERIC_RESOURCE: &str = "resource";

/// Moves resources of `arm_type` that `arm` stored generically (before a service owned the
/// type, e.g. in an older snapshot) to the owning service's record type `ty`.
pub fn adopt(
    engine: &mcle_engine_crud::CrudEngine,
    sb: &mcle_sdk::SandboxId,
    arm_type: &str,
    ty: &str,
) -> Result<(), CloudError> {
    if ty == GENERIC_RESOURCE {
        return Ok(());
    }
    for r in engine.list(sb, GENERIC_RESOURCE, "/") {
        if !r.body["type"]
            .as_str()
            .is_some_and(|t| t.eq_ignore_ascii_case(arm_type))
        {
            continue;
        }
        let target = mcle_sdk::crud::CrudTarget {
            id: r.id.clone(),
            name: r.name.clone(),
            parent: r.parent.clone(),
        };
        if engine.get(sb, ty, &r.id).is_none() {
            engine.create(sb, ty, &target, r.body.clone())?;
        }
        engine.delete(sb, GENERIC_RESOURCE, &r.id);
    }
    Ok(())
}

/// Creates a child of `parent` (display id) at `<parent>/<suffix>` unless it exists.
pub fn seed_child(
    engine: &mcle_engine_crud::CrudEngine,
    sb: &mcle_sdk::SandboxId,
    ty: &str,
    parent: &str,
    suffix: &str,
    mut body: Value,
) -> Result<(), CloudError> {
    let display = format!("{parent}/{suffix}");
    let name = suffix.rsplit('/').next().unwrap_or(suffix).to_string();
    if let Some(o) = body.as_object_mut() {
        o.insert("id".into(), Value::String(display.clone()));
        o.insert("name".into(), Value::String(name.clone()));
        o.insert("type".into(), Value::String(arm_type(&display)));
        o.insert(
            "etag".into(),
            Value::String(format!("\"{}\"", uuid::Uuid::new_v4())),
        );
    }
    let key = display.to_ascii_lowercase();
    let segs: Vec<&str> = key.split('/').filter(|s| !s.is_empty()).collect();
    let target = CrudTarget {
        id: key.clone(),
        name,
        parent: format!("/{}/", segs[..segs.len().saturating_sub(2)].join("/")),
    };
    engine.create(sb, ty, &target, body)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_from_paths() {
        let z = "/subscriptions/s/resourceGroups/rg/providers/Microsoft.Network/dnsZones/z";
        assert_eq!(arm_type(z), "Microsoft.Network/dnsZones");
        assert_eq!(
            arm_type(&format!("{z}/SOA/@")),
            "Microsoft.Network/dnsZones/SOA"
        );
        assert_eq!(
            arm_type(&format!("{z}?api-version=1")),
            "Microsoft.Network/dnsZones"
        );
        assert_eq!(arm_id(&format!("{z}/")), z);
    }

    #[test]
    fn merges_deeply() {
        let mut a = json!({"properties": {"x": 1, "y": {"z": 1}}, "sku": "a"});
        merge(
            &mut a,
            &json!({"properties": {"y": {"w": 2}}, "sku": {"name": "b"}}),
        );
        assert_eq!(
            a,
            json!({"properties": {"x": 1, "y": {"z": 1, "w": 2}}, "sku": {"name": "b"}})
        );
    }

    #[test]
    fn overlay_keeps_defaults_for_nulls() {
        let mut a = json!({"properties": {"policy": {"type": "Periodic"}, "n": 1}});
        overlay(
            &mut a,
            &json!({"properties": {"policy": null, "n": null, "m": null}}),
        );
        assert_eq!(
            a,
            json!({"properties": {"policy": {"type": "Periodic"}, "n": 1, "m": null}})
        );
    }
}
