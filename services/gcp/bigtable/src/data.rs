//! `google.bigtable.v2.Bigtable`: each call is forwarded to the emulator, under the name the
//! table has there.

use crate::{gen, invalid, Bigtable};
use mcle_cloud_gcp::emulator::not_found;
use mcle_engine_upstream::rename;
use mcle_sdk::{CloudError, MessageSink, MessageSource, OpId, RequestContext, StreamOp};
use serde_json::{json, Value};

macro_rules! streams {
    ($($method:literal => $op:ident),+ $(,)?) => {
        pub(crate) static STREAMS: &[StreamOp] = &[$(StreamOp {
            method: concat!("google.bigtable.v2.Bigtable/", $method),
            op: gen::op::$op,
        }),+];
    };
}

streams!(
    "ReadRows" => PROJECTS_INSTANCES_TABLES_READ_ROWS,
    "SampleRowKeys" => PROJECTS_INSTANCES_TABLES_SAMPLE_ROW_KEYS,
    "MutateRow" => PROJECTS_INSTANCES_TABLES_MUTATE_ROW,
    "MutateRows" => PROJECTS_INSTANCES_TABLES_MUTATE_ROWS,
    "CheckAndMutateRow" => PROJECTS_INSTANCES_TABLES_CHECK_AND_MUTATE_ROW,
    "ReadModifyWriteRow" => PROJECTS_INSTANCES_TABLES_READ_MODIFY_WRITE_ROW,
    "PingAndWarm" => PROJECTS_INSTANCES_TABLES_PING_AND_WARM,
);

impl Bigtable {
    pub(crate) async fn data(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: &mut dyn MessageSource,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        let Some(method) = STREAMS.iter().find(|s| s.op == op).map(|s| s.method) else {
            return Err(CloudError::not_implemented("bigtable", &ctx.op));
        };
        let Some(request) = input.recv().await else {
            return Err(invalid("missing request message"));
        };
        let request: Value = request?;
        // It warms the client's channel; there is nothing to forward.
        if method.ends_with("/PingAndWarm") {
            return output.send(json!({})).await;
        }
        for view in ["authorizedViewName", "materializedViewName"] {
            if request[view].as_str().is_some_and(|v| !v.is_empty()) {
                return Err(CloudError::not_implemented("bigtable", view));
            }
        }
        let profile = request["appProfileId"].as_str().unwrap_or_default();
        if !profile.is_empty() {
            let table = request["tableName"].as_str().unwrap_or_default();
            self.check_profile(&ctx.sandbox, table, profile, method)?;
        }
        if !self.active() {
            // The same message for every table, so a client learns what is missing.
            self.endpoint().await?;
        }
        let name = request["tableName"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let table = self
            .records
            .0
            .get(&ctx.sandbox, crate::admin::TABLE, &name)
            .ok_or_else(|| not_found("Table", &name))?;
        let endpoint = self.endpoint().await?;
        let server = (endpoint.host.as_str(), endpoint.port);
        let mut sent = false;
        for attempt in 0..2 {
            let engine = self.ensure_table(ctx, &endpoint, &table).await?;
            let mut forwarded = request.clone();
            rename(&mut forwarded, &name, &engine);
            let result = async {
                let mut replies = self.grpc()?.call(server, method, forwarded).await?;
                while let Some(reply) = replies.next().await? {
                    sent = true;
                    output.send(reply).await?;
                }
                Ok::<(), CloudError>(())
            }
            .await;
            match result {
                Ok(()) => return Ok(()),
                // The emulator was restarted and lost the table: create it again, once.
                Err(e) if e.code == "NOT_FOUND" && attempt == 0 && !sent => {
                    self.tracked().remove(&(ctx.sandbox.clone(), name.clone()));
                }
                Err(e) => return Err(self.client_names(e, &engine, &name)),
            }
        }
        Err(not_found("Table", &name))
    }

    /// An error with the emulator's name of a table replaced by the client's.
    pub(crate) fn client_names(&self, mut e: CloudError, engine: &str, name: &str) -> CloudError {
        e.message = e.message.replace(engine, name);
        e
    }
}
