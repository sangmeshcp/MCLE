#![forbid(unsafe_code)]
//! Managed Service for Apache Kafka. A cluster is a record; its bootstrap address is MCLE's
//! Kafka listener, and its topics and consumer groups are the listener's.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

mod topics;

use mcle_cloud_gcp::aip::{self, invalid, Kind, Records, Rules};
use mcle_engine_log::LogEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;

static CLUSTER: Kind = Kind {
    collection: "clusters",
    id_query: "clusterId",
    lro: Some("Cluster"),
    output_only: &[
        "bootstrapAddress",
        "brokerDetails",
        "effectiveCapacityConfig",
        "publicClusterDetails",
        "satisfiesPzi",
        "satisfiesPzs",
        "state",
    ],
    immutable: &[],
    timestamps: true,
};

pub struct ManagedKafka {
    records: Records,
    logs: LogEngine,
    /// What the listener does not keep about a topic created through this API, by topic name.
    topics: Store<Value>,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ManagedKafka {
        records: Records::new(
            host,
            "gcp-managedkafka",
            "gcp-managedkafka-operations",
            "google.cloud.managedkafka.v1",
        ),
        logs: LogEngine::new(host),
        topics: Store::new(host.state.clone(), "gcp-managedkafka-topics"),
        host: host.clone(),
    })
}

fn integer(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}

fn check_cluster(body: &Value) -> Result<(), CloudError> {
    let capacity = &body["capacityConfig"];
    let vcpu = integer(&capacity["vcpuCount"]).unwrap_or(0);
    let memory = integer(&capacity["memoryBytes"]).unwrap_or(0);
    if vcpu < 3 {
        return Err(invalid("capacityConfig.vcpuCount must be at least 3."));
    }
    const GIB: i64 = 1 << 30;
    if !(vcpu.saturating_mul(GIB)..=vcpu.saturating_mul(8 * GIB)).contains(&memory) {
        return Err(invalid(
            "capacityConfig.memoryBytes must be between 1 and 8 GiB per vCPU.",
        ));
    }
    let access = &body["gcpConfig"]["accessConfig"];
    let networks = access["networkConfigs"].as_array();
    let subnets = networks.is_some_and(|n| {
        !n.is_empty()
            && n.iter()
                .all(|c| c["subnet"].as_str().is_some_and(|s| !s.is_empty()))
    });
    if !subnets {
        return Err(invalid(
            "gcpConfig.accessConfig.networkConfigs must name at least one subnet.",
        ));
    }
    if access["publicClusterConfig"]["enabled"] == true {
        return Err(invalid("MCLE does not support public clusters."));
    }
    if body["tlsConfig"]["trustConfig"].is_object() {
        return Err(invalid("MCLE does not support mutual TLS on a cluster."));
    }
    Ok(())
}

impl Rules for ManagedKafka {
    fn create(
        &self,
        _ctx: &RequestContext,
        _kind: &Kind,
        name: &str,
        body: &mut Value,
    ) -> Result<(), CloudError> {
        aip::check_id(name.rsplit('/').next().unwrap_or_default())?;
        check_cluster(body)?;
        if body["kafkaVersion"].as_str().is_none_or(str::is_empty) {
            body["kafkaVersion"] = json!("3.7.1");
        }
        Ok(())
    }

    fn update(
        &self,
        _ctx: &RequestContext,
        _kind: &Kind,
        _name: &str,
        old: &Value,
        new: &mut Value,
    ) -> Result<(), CloudError> {
        if old["gcpConfig"]["kmsKey"] != new["gcpConfig"]["kmsKey"] {
            return Err(invalid("gcpConfig.kmsKey cannot be changed."));
        }
        check_cluster(new)
    }

    fn delete(
        &self,
        ctx: &RequestContext,
        _kind: &Kind,
        name: &str,
        _input: &OpInput,
    ) -> Result<(), CloudError> {
        self.drop_topics(ctx, name);
        Ok(())
    }

    fn view(&self, _ctx: &RequestContext, _kind: &Kind, body: &mut Value) {
        body["state"] = json!("ACTIVE");
        if let Some(listener) = mcle_wire_kafka::listening(&self.host) {
            body["bootstrapAddress"] = json!(listener.address);
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ManagedKafka {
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
        let name = meta.name;
        match name.rsplit('.').nth(1).unwrap_or_default() {
            "operations" => self.records.operations_op(ctx, name, &input),
            "clusters" => self.records.serve(ctx, name, &input, &CLUSTER, self),
            "topics" => self.topic_op(ctx, name, &input),
            "consumerGroups" => self.group_op(ctx, name, &input),
            _ => Err(CloudError::not_implemented("managedkafka", name)),
        }
    }
}
