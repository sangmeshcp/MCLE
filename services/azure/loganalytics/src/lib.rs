#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::sas::key;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

const WS: &str = "workspace";
const ROTATION: &str = "shared_key_rotation";

/// Generic ARM CRUD for workspaces; a workspace gets its customer id (the id agents send
/// data to) and shared keys that can be regenerated.
pub struct LogAnalytics {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(LogAnalytics {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
    })
}

impl LogAnalytics {
    fn shared_keys(
        &self,
        ctx: &RequestContext,
        ws: &str,
        regenerate: bool,
    ) -> Result<OpOutput, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let ws_key = ws.to_ascii_lowercase();
        if engine.get(sb, WS, &ws_key).is_none() {
            return Err(CloudError::not_found(format!(
                "The Resource 'Microsoft.OperationalInsights/workspaces/{}' was not found.",
                ws.rsplit('/').next().unwrap_or_default()
            ))
            .with_code("ResourceNotFound"));
        }
        let id = format!("{ws_key}/sharedkeyrotation");
        let current = engine.get(sb, ROTATION, &id);
        let mut n = current
            .as_ref()
            .and_then(|r| r.body["n"].as_u64())
            .unwrap_or(0);
        if regenerate {
            n += 1;
            match current {
                Some(rec) => {
                    engine.replace(sb, rec, json!({"n": n}))?;
                }
                None => {
                    let t = CrudTarget {
                        id,
                        name: "sharedkeyrotation".into(),
                        parent: format!("{ws_key}/"),
                    };
                    engine.create(sb, ROTATION, &t, json!({"n": n}))?;
                }
            }
        }
        let seed = format!("{ws_key}#{n}");
        Ok(OpOutput::json(json!({
            "primarySharedKey": key(&seed, 1),
            "secondarySharedKey": key(&seed, 2)
        })))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for LogAnalytics {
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
        let id = arm_id(&input.path);
        let ws = id.rsplit_once('/').map(|(w, _)| w).unwrap_or_default();
        match meta.name {
            "SharedKeys_GetSharedKeys" => return self.shared_keys(ctx, ws, false),
            "SharedKeys_Regenerate" => return self.shared_keys(ctx, ws, true),
            // Deleting a workspace removes it outright; there is no soft-deleted state.
            "DeletedWorkspaces_List" | "DeletedWorkspaces_ListByResourceGroup" => {
                return Ok(OpOutput::json(json!({"value": []})))
            }
            _ => {}
        }
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("loganalytics", meta.name))?;
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let previous = engine.get(sb, WS, &id.to_ascii_lowercase());
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match binding.verb {
            CrudVerb::Upsert | CrudVerb::Update => {
                if let Some(rec) = engine.get(sb, WS, &id.to_ascii_lowercase()) {
                    let fmt = |t: time::OffsetDateTime| {
                        t.format(&time::format_description::well_known::Rfc3339)
                            .unwrap_or_default()
                    };
                    let customer = previous
                        .as_ref()
                        .and_then(|p| {
                            p.body["properties"]["customerId"]
                                .as_str()
                                .map(String::from)
                        })
                        .unwrap_or_else(|| self.host.ids.uuid().to_string());
                    let created = previous.as_ref().map(|p| p.created).unwrap_or(rec.created);
                    let mut body = rec.body.clone();
                    let p = &mut body["properties"];
                    p["customerId"] = json!(customer);
                    p["createdDate"] = json!(fmt(created));
                    p["modifiedDate"] = json!(fmt(rec.updated));
                    let rec = engine.replace(sb, rec, body)?;
                    out.body = Body::Json(rec.body);
                }
            }
            CrudVerb::Delete => delete_descendants(engine, sb, &id),
            _ => {}
        }
        Ok(out)
    }
}
