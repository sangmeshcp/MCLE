#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod messages;

use mcle_cloud_oci::ocid::{defaults, Kind, Ocids};
use mcle_engine_log::LogEngine;
use mcle_engine_pubsub::relay;
use mcle_sdk::inspect::{Container, ContainerKind, InspectedMessage};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use mcle_sdk::{CloudId, Inspector, SandboxId};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub(crate) static KINDS: [Kind; 3] = [
    Kind::new("Stream", "Streams", "streamId", "stream", "ACTIVE"),
    Kind::new(
        "StreamPool",
        "StreamPools",
        "streamPoolId",
        "streampool",
        "ACTIVE",
    )
    .with_entity("stream_pool"),
    Kind::new(
        "ConnectHarness",
        "ConnectHarnesses",
        "connectHarnessId",
        "connectharness",
        "ACTIVE",
    )
    .with_entity("connect_harness"),
];

/// Streaming: stream pools and the streams in them.
pub struct Streaming {
    ocids: Ocids,
    logs: LogEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let streaming = Arc::new(Streaming {
        ocids: Ocids::new(host),
        logs: LogEngine::new(host),
    });
    // Connector Hub writes to a stream through the bus, which belongs to the host the facade
    // holds, so the facade is held weakly.
    let handler = Arc::downgrade(&streaming);
    relay::on(
        host,
        "streaming",
        "oci:streaming:PutMessages",
        move |ctx, put| {
            let Some(streaming) = handler.upgrade() else {
                return Ok(());
            };
            let input = OpInput {
                method: "POST".into(),
                path: String::new(),
                query: Vec::new(),
                path_params: vec![(
                    "streamId".into(),
                    put["streamId"].as_str().unwrap_or_default().into(),
                )],
                headers: Vec::new(),
                body: json!({"messages": put["messages"]}),
                raw: Default::default(),
            };
            streaming.messages(ctx, "PutMessages", &input).map(|_| ())
        },
    );
    streaming
}

fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    match kind.noun {
        "Stream" => {
            // The log is built with one entry per partition.
            if b.get("partitions")
                .and_then(Value::as_u64)
                .is_some_and(|n| n > 1024)
            {
                return Err(CloudError::invalid("partitions must be at most 1024"));
            }
            defaults(b, json!({"partitions": 1, "retentionInHours": 24}))
        }
        "ConnectHarness" => defaults(b, json!({"lifecycleStateDetails": null})),
        "StreamPool" => defaults(
            b,
            json!({"isPrivate": false, "privateEndpointSettings": null, "customEncryptionKey": {"keyState": "NONE", "kmsKeyId": null}, "kafkaSettings": {"autoCreateTopicsEnable": false, "logRetentionHours": 24, "numPartitions": 1, "bootstrapServers": null}}),
        ),
        _ => {}
    }
    Ok(())
}

impl Streaming {
    /// The compartment's `DefaultPool`, which holds streams created without a pool.
    fn default_pool(
        &self,
        ctx: &RequestContext,
        compartment: Option<&str>,
    ) -> Result<Value, CloudError> {
        let compartment = compartment.unwrap_or_default();
        if let Some(p) = self
            .ocids
            .all(ctx, &KINDS[1], Some(compartment))
            .into_iter()
            .find(|p| p["name"] == "DefaultPool")
        {
            return Ok(p);
        }
        let mut b = Map::new();
        b.insert("compartmentId".into(), json!(compartment));
        b.insert("name".into(), json!("DefaultPool"));
        fill(&KINDS[1], &mut b)?;
        self.ocids.create(ctx, &KINDS[1], b)
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(out) = self.ocids.serve_work_requests(ctx, op, input) {
            // Streaming wraps work request errors in a collection.
            return match op {
                "ListWorkRequestErrors" => out.map(|_| OpOutput::json(json!({"items": []}))),
                _ => out,
            };
        }
        if matches!(
            op,
            "PutMessages"
                | "GetMessages"
                | "CreateCursor"
                | "CreateGroupCursor"
                | "GetGroup"
                | "UpdateGroup"
                | "ConsumerCommit"
                | "ConsumerHeartbeat"
        ) {
            return self.messages(ctx, op, input);
        }
        if op == "DeleteStream" {
            self.remove_log(ctx, input.param("streamId").unwrap_or_default());
        }
        let mut input = input.clone();
        match op {
            "CreateStream" => {
                if input.body["streamPoolId"].is_null() {
                    let pool = self.default_pool(ctx, input.body["compartmentId"].as_str())?;
                    input.body["streamPoolId"] = pool["id"].clone();
                }
                self.ocids.inherit(
                    ctx,
                    &KINDS[1],
                    &mut input.body,
                    "streamPoolId",
                    &["compartmentId"],
                )?;
                let region = Ocids::region(ctx);
                input.body["messagesEndpoint"] = json!(format!(
                    "https://cell-1.streaming.{region}.oci.oraclecloud.com"
                ));
            }
            "CreateConnectHarness" => {
                self.ocids.refuse_duplicate(
                    ctx,
                    &KINDS[2],
                    &input.body,
                    "name",
                    "compartmentId",
                )?;
            }
            "CreateStreamPool" => {
                self.ocids.refuse_duplicate(
                    ctx,
                    &KINDS[1],
                    &input.body,
                    "name",
                    "compartmentId",
                )?;
            }
            "DeleteStreamPool" => {
                let id = input.param("streamPoolId").unwrap_or_default();
                self.ocids
                    .refuse_children(ctx, &KINDS[0], "streamPoolId", id)?;
            }
            _ => {}
        }
        self.ocids
            .serve(ctx, &KINDS, op, &input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("streaming", op)))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Streaming {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }
    fn inspector(&self) -> Option<&dyn Inspector> {
        Some(self)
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
        self.handle(ctx, meta.name, &input)
    }
}

impl Inspector for Streaming {
    fn containers(&self, sb: &SandboxId) -> Vec<Container> {
        self.logs
            .list(sb, "ocistream/")
            .into_iter()
            .map(|(key, _)| {
                let name = key.rsplit('/').next().unwrap_or(&key).to_string();
                Container::new(
                    Some(CloudId::OCI),
                    "streaming",
                    ContainerKind::Stream,
                    name,
                    key,
                )
            })
            .collect()
    }

    fn messages(&self, sb: &SandboxId, id: &str, limit: usize) -> Vec<InspectedMessage> {
        self.logs.inspect(sb, id, limit)
    }
}
