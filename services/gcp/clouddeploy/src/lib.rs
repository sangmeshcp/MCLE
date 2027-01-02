#![forbid(unsafe_code)]
//! Cloud Deploy: delivery pipelines, targets and custom target types as a control plane.
//! Nothing is rendered or deployed.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::aip::{self, invalid, Kind, Records, Rules};
use mcle_cloud_gcp::{iam, query, ts};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const OUTPUT: [&str; 7] = [
    "uid",
    "createTime",
    "updateTime",
    "etag",
    "condition",
    "targetId",
    "customTargetTypeId",
];

const fn kind(collection: &'static str, id_query: &'static str, lro: &'static str) -> Kind {
    Kind {
        collection,
        id_query,
        lro: Some(lro),
        output_only: &OUTPUT,
        immutable: &[],
        timestamps: true,
    }
}

static PIPELINE: Kind = kind(
    "deliveryPipelines",
    "deliveryPipelineId",
    "DeliveryPipeline",
);
static TARGET: Kind = kind("targets", "targetId", "Target");
static CUSTOM: Kind = kind(
    "customTargetTypes",
    "customTargetTypeId",
    "CustomTargetType",
);

/// Where a target deploys; exactly one is set.
const DESTINATIONS: [&str; 5] = ["gke", "anthosCluster", "run", "multiTarget", "customTarget"];

struct Deploy {
    host: Host,
    records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Deploy {
        host: host.clone(),
        records: Records::new(
            host,
            "gcp-clouddeploy",
            "gcp-clouddeploy-operations",
            "google.cloud.deploy.v1",
        ),
    })
}

fn named(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.is_empty())
}

fn check_pipeline(body: &Value) -> Result<(), CloudError> {
    let stages = body["serialPipeline"]["stages"].as_array();
    for stage in stages.into_iter().flatten() {
        let id = stage["targetId"].as_str().unwrap_or_default();
        if id.is_empty() {
            return Err(invalid("Every stage needs a targetId."));
        }
        aip::check_id(id)?;
    }
    Ok(())
}

fn check_target(body: &Value) -> Result<(), CloudError> {
    let set: Vec<&str> = DESTINATIONS
        .into_iter()
        .filter(|k| !body[*k].is_null())
        .collect();
    let [destination] = set[..] else {
        return Err(invalid(format!(
            "Exactly one of {} must be set.",
            DESTINATIONS.join(", ")
        )));
    };
    let value = &body[destination];
    let missing = match destination {
        "run" if !named(&value["location"]) => Some("run.location"),
        "gke" if !named(&value["cluster"]) => Some("gke.cluster"),
        "anthosCluster" if !named(&value["membership"]) => Some("anthosCluster.membership"),
        "customTarget" if !named(&value["customTargetType"]) => {
            Some("customTarget.customTargetType")
        }
        "multiTarget" if !named(&value["targetIds"][0]) => Some("multiTarget.targetIds"),
        _ => None,
    };
    match missing {
        Some(field) => Err(invalid(format!("{field} is required."))),
        None => Ok(()),
    }
}

impl Deploy {
    fn check(&self, kind: &Kind, body: &mut Value) -> Result<(), CloudError> {
        match kind.collection {
            "deliveryPipelines" => check_pipeline(body)?,
            "targets" => check_target(body)?,
            _ => {
                if !body["customActions"].is_null()
                    && !named(&body["customActions"]["deployAction"])
                {
                    return Err(invalid("customActions.deployAction is required."));
                }
            }
        }
        body["etag"] = json!(self.host.ids.hex(16));
        Ok(())
    }
}

impl Rules for Deploy {
    fn create(
        &self,
        _ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        body: &mut Value,
    ) -> Result<(), CloudError> {
        let id = name.rsplit('/').next().unwrap_or_default();
        aip::check_id(id)?;
        self.check(kind, body)?;
        body["uid"] = json!(self.host.ids.uuid().to_string());
        match kind.collection {
            "targets" => body["targetId"] = json!(id),
            "customTargetTypes" => body["customTargetTypeId"] = body["uid"].clone(),
            _ => {}
        }
        Ok(())
    }

    fn update(
        &self,
        _ctx: &RequestContext,
        kind: &Kind,
        _name: &str,
        _old: &Value,
        new: &mut Value,
    ) -> Result<(), CloudError> {
        self.check(kind, new)
    }

    fn view(&self, ctx: &RequestContext, kind: &Kind, body: &mut Value) {
        if kind.collection != "deliveryPipelines" {
            return;
        }
        let parent = body["name"]
            .as_str()
            .and_then(|n| n.split_once("/deliveryPipelines/"))
            .map(|(p, _)| p.to_string())
            .unwrap_or_default();
        let missing: Vec<String> = body["serialPipeline"]["stages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["targetId"].as_str())
            .map(|id| format!("{parent}/targets/{id}"))
            .filter(|name| self.records.get(&ctx.sandbox, name).is_none())
            .collect();
        body["condition"] = json!({"targetsPresentCondition": {
            "status": missing.is_empty(),
            "missingTargets": missing,
            "updateTime": ts(self.host.clock.now()),
        }});
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Deploy {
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
        let op = meta.name;
        if op.starts_with("projects.locations.operations.") {
            return self.records.operations_op(ctx, op, &input);
        }
        if op.ends_with("IamPolicy") || op.ends_with(".testIamPermissions") {
            let name = iam::resource_name(&input);
            self.records.require(&ctx.sandbox, &name)?;
            return iam::serve_policy_op(&self.host, ctx, op, &name, &input)
                .unwrap_or_else(|| Err(CloudError::not_implemented("clouddeploy", op)));
        }
        if let Some(refused) = ["validateOnly", "allowMissing"]
            .into_iter()
            .find(|p| query(&input, p) == Some("true"))
        {
            return Err(invalid(format!("MCLE does not support {refused}.")));
        }
        let collection = op.rsplit('.').nth(1).unwrap_or_default();
        let kind = [&PIPELINE, &TARGET, &CUSTOM]
            .into_iter()
            .find(|k| k.collection == collection)
            .ok_or_else(|| CloudError::not_implemented("clouddeploy", op))?;
        self.records.serve(ctx, op, &input, kind, self)
    }
}
