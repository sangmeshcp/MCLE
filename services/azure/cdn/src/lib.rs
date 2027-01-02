#![forbid(unsafe_code)]
//! Front Door Standard and Premium: profiles, endpoints, origin groups, origins, routes, rule
//! sets, rules and custom domains as validated resources. No request is served.

#[path = "../gen/mod.rs"]
pub mod gen;

mod model;

use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudRecord, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use model::{bad_request, Kind};
use serde_json::json;
use std::sync::Arc;

pub struct Cdn {
    generic: GenericCrudFacade,
    host: Host,
    lock: tokio::sync::Mutex<()>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Cdn {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
        lock: tokio::sync::Mutex::new(()),
    })
}

impl Cdn {
    fn record(&self, ctx: &RequestContext, kind: Kind, id: &str) -> Option<CrudRecord> {
        self.generic
            .engine()
            .get(&ctx.sandbox, kind.resource(), &id.to_ascii_lowercase())
    }

    /// Every resource of a kind below `prefix`.
    fn below(&self, ctx: &RequestContext, kind: Kind, prefix: &str) -> Vec<CrudRecord> {
        self.generic.engine().list(
            &ctx.sandbox,
            kind.resource(),
            &format!("{}/", prefix.to_ascii_lowercase()),
        )
    }

    fn action(
        &self,
        ctx: &RequestContext,
        meta: &'static OpMeta,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (resource, _) = id.rsplit_once('/').unwrap_or_default();
        let kind = if meta.name.starts_with("AFDEndpoints_") {
            Kind::Endpoint
        } else {
            Kind::CustomDomain
        };
        let rec = self
            .record(ctx, kind, resource)
            .ok_or_else(|| model::not_found(resource))?;
        match meta.name {
            "AFDEndpoints_PurgeContent" => {
                let paths = input.body["contentPaths"].as_array();
                if paths.is_none_or(|p| {
                    p.is_empty()
                        || p.iter()
                            .any(|v| !v.as_str().is_some_and(|s| s.starts_with('/')))
                }) {
                    return Err(bad_request(
                        "'contentPaths' must list paths that start with '/'.",
                    ));
                }
                // Nothing is cached, so there is nothing to purge.
                Ok(OpOutput::empty(200))
            }
            _ => {
                let mut body = rec.body.clone();
                body["properties"]["validationProperties"] = model::validation(&self.host);
                body["properties"]["domainValidationState"] = json!("Pending");
                let rec = self.generic.engine().replace(&ctx.sandbox, rec, body)?;
                Ok(OpOutput::json(rec.body))
            }
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Cdn {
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
        let id = arm_id(&input.path);
        let _guard = self.lock.lock().await;
        let Some(binding) = meta.crud else {
            return match meta.name {
                "AFDEndpoints_PurgeContent" | "AFDCustomDomains_RefreshValidationToken" => {
                    self.action(ctx, meta, &id, &input)
                }
                _ => Err(CloudError::not_implemented("cdn", meta.name)),
            };
        };
        let kind =
            Kind::of(binding.resource).ok_or_else(|| CloudError::internal("unknown resource"))?;
        // A list names the collection; anything else names the item in it.
        let collection = match binding.verb {
            CrudVerb::List => id.as_str(),
            _ => id.rsplit_once('/').map(|(c, _)| c).unwrap_or_default(),
        };
        if let Some(parent) = kind.parent() {
            let owner = collection
                .rsplit_once('/')
                .map(|(p, _)| p)
                .unwrap_or_default();
            if self.record(ctx, parent, owner).is_none() {
                return Err(CloudError::not_found(format!(
                    "Can not perform the requested operation because the parent resource \
                     '{owner}' could not be found."
                ))
                .with_code("ParentResourceNotFound"));
            }
        }
        match binding.verb {
            CrudVerb::Upsert | CrudVerb::Update => {
                let previous = self.record(ctx, kind, &id).map(|r| r.body);
                let patch = input.method.eq_ignore_ascii_case("PATCH");
                let next = match &previous {
                    Some(old) if patch => {
                        let mut next = old.clone();
                        mcle_cloud_azure::shaper::merge(&mut next, &input.body);
                        next
                    }
                    // A PATCH of a resource that is not there is the generic 404.
                    None if patch => return self.generic.serve_now(ctx, meta, input),
                    _ => input.body.clone(),
                };
                self.validate(ctx, kind, &id, previous.as_ref(), &next)?;
                let mut out = self.generic.serve_now(ctx, meta, input)?;
                if let Some(rec) = self.record(ctx, kind, &id) {
                    let mut body = rec.body.clone();
                    model::normalize(&self.host, kind, previous.as_ref(), &mut body);
                    let rec = self.generic.engine().replace(&ctx.sandbox, rec, body)?;
                    out.body = Body::Json(rec.body);
                }
                Ok(out)
            }
            CrudVerb::Delete if self.record(ctx, kind, &id).is_none() => Ok(OpOutput::empty(204)),
            CrudVerb::Delete => {
                self.refuse_if_used(ctx, kind, &id)?;
                let out = self.generic.serve_now(ctx, meta, input)?;
                delete_descendants(self.generic.engine(), &ctx.sandbox, &id);
                Ok(out)
            }
            _ => self.generic.serve_now(ctx, meta, input),
        }
    }
}
