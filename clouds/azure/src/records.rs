//! Resource-manager facades whose resources are records with a few checks and actions. Every
//! request holds one lock, so a check and the write it allows cannot be separated.

use crate::shaper::{arm_id, delete_descendants};
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudRecord, CrudResource, CrudVerb, Host, OpId, OpInput,
    OpMeta, OpOutput, RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::Value;
use std::sync::Arc;

pub trait Rules: Send + Sync + 'static {
    /// Refuses a create or update of `resource` before it happens. `previous` is the stored
    /// body, when there is one.
    fn check(
        &self,
        _resource: &str,
        _input: &OpInput,
        _previous: Option<&Value>,
    ) -> Result<(), CloudError> {
        Ok(())
    }

    /// Fills in what the service sets on a body just written.
    fn saved(
        &self,
        _ctx: &RequestContext,
        _resource: &str,
        _body: &mut Value,
        _previous: Option<&Value>,
    ) {
    }

    /// The status of a PUT that created the resource; some are specified to answer 200 only.
    fn created(&self, _resource: &str) -> u16 {
        201
    }

    /// An operation that is not one of the standard methods, on the stored body of the resource
    /// it acts on. `rest` is what the path adds after that resource. Changes to `body` are kept.
    fn action(
        &self,
        ctx: &RequestContext,
        op: &str,
        _body: &mut Value,
        _rest: &[&str],
        _input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        Err(CloudError::not_implemented(&ctx.service, op))
    }

    /// An operation on no resource, such as a name availability check.
    fn global(
        &self,
        _engine: &CrudEngine,
        _ctx: &RequestContext,
        _op: &str,
        _input: &OpInput,
    ) -> Option<Result<OpOutput, CloudError>> {
        None
    }
}

pub struct Records {
    manifest: &'static ServiceManifest,
    routes: &'static RouteTable,
    ops: &'static [OpMeta],
    generic: GenericCrudFacade,
    rules: Box<dyn Rules>,
    lock: tokio::sync::Mutex<()>,
}

/// The record whose id is `key` (lowercased), of any type.
pub fn find(engine: &CrudEngine, ctx: &RequestContext, key: &str) -> Option<CrudRecord> {
    engine
        .list_all_with_id_prefix(&ctx.sandbox, key)
        .into_iter()
        .find(|r| r.id == key)
}

/// The `<parent>` of `…/providers/<ns>/<type>/<name>/<childType>/<childName>`, or of the list
/// of those children; `None` for a resource that sits directly in a resource group.
fn parent(id: &str, list: bool) -> Option<String> {
    let at = id.to_ascii_lowercase().find("/providers/")?;
    let segments: Vec<&str> = id[at + "/providers/".len()..].split('/').collect();
    // The namespace, then a pair per level (a list ends with a type alone).
    let levels = segments.len().saturating_sub(1 + usize::from(list)) / 2;
    let keep = match (list, levels) {
        (true, 0) | (false, 0 | 1) => return None,
        (true, n) => 1 + n * 2,
        (false, n) => 1 + (n - 1) * 2,
    };
    Some(format!(
        "{}/providers/{}",
        &id[..at],
        segments[..keep].join("/")
    ))
}

impl Records {
    pub fn facade(
        host: &Host,
        adapter: &dyn CloudAdapter,
        manifest: &'static ServiceManifest,
        routes: &'static RouteTable,
        ops: &'static [OpMeta],
        resources: &'static [CrudResource],
        rules: Box<dyn Rules>,
    ) -> Arc<dyn ServiceFacade> {
        let shaper = adapter
            .crud_shaper(manifest.protocol)
            .unwrap_or_else(|| Arc::new(NoShaper));
        Arc::new(Records {
            manifest,
            routes,
            ops,
            generic: GenericCrudFacade::new(host, manifest, routes, ops, resources, shaper),
            rules,
            lock: tokio::sync::Mutex::new(()),
        })
    }

    fn act(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let engine = self.generic.engine();
        if let Some(done) = self.rules.global(engine, ctx, meta.name, input) {
            return done;
        }
        let path = arm_id(&input.path);
        let segments: Vec<&str> = path.split('/').collect();
        let (record, used) = (1..segments.len())
            .rev()
            .find_map(|n| {
                let key = segments[..n].join("/").to_ascii_lowercase();
                find(engine, ctx, &key).map(|r| (r, n))
            })
            .ok_or_else(|| {
                CloudError::not_found(format!("The Resource '{path}' was not found."))
                    .with_code("ResourceNotFound")
            })?;
        let before = record.body.clone();
        let mut body = before.clone();
        let out = self
            .rules
            .action(ctx, meta.name, &mut body, &segments[used..], input)?;
        if body != before {
            engine.replace(&ctx.sandbox, record, body)?;
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Records {
    fn manifest(&self) -> &'static ServiceManifest {
        self.manifest
    }
    fn routes(&self) -> &'static RouteTable {
        self.routes
    }
    fn ops(&self) -> &'static [OpMeta] {
        self.ops
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = self
            .ops
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let _guard = self.lock.lock().await;
        let Some(binding) = meta.crud else {
            return self.act(ctx, meta, &input);
        };
        let engine = self.generic.engine();
        let id = arm_id(&input.path);
        let key = id.to_ascii_lowercase();
        if let Some(parent) = parent(&id, binding.verb == CrudVerb::List) {
            if find(engine, ctx, &parent.to_ascii_lowercase()).is_none() {
                return Err(CloudError::not_found(format!(
                    "Can not perform requested operation on nested resource. Parent resource \
                     '{parent}' not found."
                ))
                .with_code("ParentResourceNotFound"));
            }
        }
        let writes = matches!(binding.verb, CrudVerb::Upsert | CrudVerb::Update);
        let previous = find(engine, ctx, &key).map(|r| r.body);
        if writes {
            let properties = &input.body["properties"];
            if !(properties.is_null() || properties.is_object()) {
                return Err(CloudError::invalid("properties must be an object.")
                    .with_code("InvalidRequestContent"));
            }
            self.rules
                .check(binding.resource, &input, previous.as_ref())?;
        }
        let mut out = self.generic.serve(ctx, meta, input).await?;
        match binding.verb {
            CrudVerb::Upsert | CrudVerb::Update => {
                if out.status == 201 {
                    out.status = self.rules.created(binding.resource);
                }
                if let Some(record) = engine.get(&ctx.sandbox, binding.resource, &key) {
                    let mut body = record.body.clone();
                    self.rules
                        .saved(ctx, binding.resource, &mut body, previous.as_ref());
                    if body != record.body {
                        engine.replace(&ctx.sandbox, record, body.clone())?;
                    }
                    if matches!(out.body, Body::Json(_)) {
                        out.body = Body::Json(body);
                    }
                }
            }
            CrudVerb::Delete => delete_descendants(engine, &ctx.sandbox, &id),
            _ => {}
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::parent;

    #[test]
    fn parents_of_nested_resources() {
        let base = "/subscriptions/s/resourceGroups/g/providers/Microsoft.X";
        let nested = format!("{base}/factories/f/pipelines/p");
        assert_eq!(parent(&nested, false), Some(format!("{base}/factories/f")));
        assert_eq!(
            parent(&format!("{base}/factories/f/pipelines"), true),
            Some(format!("{base}/factories/f"))
        );
        assert_eq!(parent(&format!("{base}/factories/f"), false), None);
        assert_eq!(parent(&format!("{base}/factories"), true), None);
    }
}
