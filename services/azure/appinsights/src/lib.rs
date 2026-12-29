#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::sas::segment_after;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const BILLING: &str = "billing_features";

/// Generic ARM CRUD; a component gets its instrumentation key and connection string, and
/// keeps a current-billing-features singleton.
pub struct AppInsights {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(AppInsights {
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

fn default_billing() -> Value {
    json!({"CurrentBillingFeatures": ["Basic"], "DataVolumeCap": {"Cap": 100.0, "ResetTime": 0,
        "WarningThreshold": 90, "StopSendNotificationWhenHitThreshold": false,
        "StopSendNotificationWhenHitCap": false, "MaxHistoryCap": 1000.0}})
}

impl AppInsights {
    fn component_or_404(&self, ctx: &RequestContext, component: &str) -> Result<Value, CloudError> {
        let key = component.to_ascii_lowercase();
        match self.generic.engine().get(&ctx.sandbox, "component", &key) {
            Some(rec) => Ok(rec.body),
            None => Err(CloudError::not_found(format!(
                "The Resource 'Microsoft.Insights/components/{}' was not found.",
                component.rsplit('/').next().unwrap_or_default()
            ))
            .with_code("ResourceNotFound")),
        }
    }

    fn billing(
        &self,
        ctx: &RequestContext,
        component: &str,
        update: Option<Value>,
    ) -> Result<Value, CloudError> {
        self.component_or_404(ctx, component)?;
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let id = format!("{}/currentbillingfeatures", component.to_ascii_lowercase());
        let current = engine.get(sb, BILLING, &id);
        let Some(body) = update else {
            return Ok(current.map(|r| r.body).unwrap_or_else(default_billing));
        };
        let mut next = current
            .as_ref()
            .map(|r| r.body.clone())
            .unwrap_or_else(default_billing);
        if let (Some(n), Some(b)) = (next.as_object_mut(), body.as_object()) {
            for (k, v) in b {
                n.insert(k.clone(), v.clone());
            }
        }
        match current {
            Some(rec) => engine.replace(sb, rec, next.clone())?,
            None => {
                let t = CrudTarget {
                    id: id.clone(),
                    name: "currentbillingfeatures".into(),
                    parent: format!("{}/", component.to_ascii_lowercase()),
                };
                engine.create(sb, BILLING, &t, next.clone())?;
                return Ok(next);
            }
        };
        Ok(next)
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for AppInsights {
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
        let component = id.rsplit_once('/').map(|(c, _)| c).unwrap_or_default();
        match meta.name {
            "ComponentCurrentBillingFeatures_Get" => {
                return Ok(OpOutput::json(self.billing(ctx, component, None)?));
            }
            "ComponentCurrentBillingFeatures_Update" => {
                let body = input.body.clone();
                return Ok(OpOutput::json(self.billing(ctx, component, Some(body))?));
            }
            "ComponentQuotaStatus_Get" => {
                let body = self.component_or_404(ctx, component)?;
                let app = body["properties"]["AppId"].as_str().unwrap_or_default();
                return Ok(OpOutput::json(
                    json!({"AppId": app, "ShouldBeThrottled": false, "ExpirationTime": null}),
                ));
            }
            _ => {}
        }
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("appinsights", meta.name))?;
        let category = input.query("category").map(str::to_string);
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let previous = engine.get(sb, "component", &id.to_ascii_lowercase());
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match binding.verb {
            CrudVerb::Upsert | CrudVerb::Update => {
                if let Some(rec) = engine.get(sb, "component", &id.to_ascii_lowercase()) {
                    let kept = |k: &str| {
                        previous
                            .as_ref()
                            .and_then(|p| p.body["properties"][k].as_str().map(String::from))
                            .unwrap_or_else(|| self.host.ids.uuid().to_string())
                    };
                    let name = id.rsplit('/').next().unwrap_or_default();
                    let ikey = kept("InstrumentationKey");
                    let app_id = kept("AppId");
                    let created = previous
                        .as_ref()
                        .map(|p| p.created)
                        .unwrap_or(rec.created)
                        .format(&time::format_description::well_known::Rfc3339)
                        .unwrap_or_default();
                    let location = rec.body["location"]
                        .as_str()
                        .unwrap_or("eastus")
                        .to_string();
                    let mut body = rec.body.clone();
                    let p = &mut body["properties"];
                    p["ApplicationId"] = json!(name);
                    p["Name"] = json!(name);
                    p["AppId"] = json!(app_id);
                    p["InstrumentationKey"] = json!(ikey);
                    p["ConnectionString"] = json!(format!(
                        "InstrumentationKey={ikey};IngestionEndpoint=https://{location}-0.in.applicationinsights.azure.com/;LiveEndpoint=https://{location}.livediagnostics.monitor.azure.com/;ApplicationId={app_id}"
                    ));
                    p["CreationDate"] = json!(created);
                    p["TenantId"] = json!(segment_after(&id, "subscriptions").unwrap_or_default());
                    let rec = engine.replace(sb, rec, body)?;
                    out.body = Body::Json(rec.body);
                }
            }
            CrudVerb::Delete => delete_descendants(engine, sb, &id),
            CrudVerb::List if meta.name == "Workbooks_ListByResourceGroup" => {
                if let (Some(cat), Body::Json(v)) = (category, &mut out.body) {
                    if let Some(items) = v["value"].as_array_mut() {
                        items.retain(|w| w["properties"]["category"].as_str() == Some(&cat));
                    }
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
