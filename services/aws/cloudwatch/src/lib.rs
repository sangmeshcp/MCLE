#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::shaper::filter_list;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudResult;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudShaper, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

/// Metric alarms are generic CRUD; `DescribeAlarms` filters and `DeleteAlarms` is a batch.
pub struct CloudWatch {
    generic: GenericCrudFacade,
    shaper: Arc<dyn CrudShaper>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(CloudWatch {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper.clone(),
        ),
        shaper,
    })
}

fn parent(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Aws { account, region } => format!("{account}/{region}"),
        _ => "000000000000/us-east-1".into(),
    }
}

#[async_trait::async_trait]
impl ServiceFacade for CloudWatch {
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
        let res = gen::CRUD_RESOURCES
            .first()
            .ok_or_else(|| CloudError::internal("undeclared resource"))?;
        let names: Vec<String> = input.body["AlarmNames"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        match meta.name {
            "DescribeAlarms" => {
                let types = &input.body["AlarmTypes"];
                let metric = types
                    .as_array()
                    .is_none_or(|t| t.contains(&json!("MetricAlarm")));
                let recs = if metric {
                    self.generic
                        .engine()
                        .list(&ctx.sandbox, res.type_name, &parent(ctx))
                } else {
                    vec![]
                };
                let fields = input.body.as_object().cloned().unwrap_or_default();
                let recs = filter_list(res, meta.name, &fields, recs)?;
                self.shaper
                    .render(ctx, res, CrudVerb::List, CrudResult::Many(&recs))
            }
            // Unknown names are ignored, as in AWS.
            "DeleteAlarms" => {
                for name in names {
                    let id = format!("{}/{name}", parent(ctx));
                    self.generic
                        .engine()
                        .delete(&ctx.sandbox, res.type_name, &id);
                }
                Ok(OpOutput::json(json!({})))
            }
            _ => self.generic.dispatch(ctx, op, input).await,
        }
    }
}
