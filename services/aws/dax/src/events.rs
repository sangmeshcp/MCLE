//! What happened to clusters and groups, as `DescribeEvents` reports it.

use crate::{fault, parent, str_of, Dax};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

const EVENT: &str = "dax-event";
/// Events are kept this long, in minutes; it is also how far back they are shown by default.
const DAY: i64 = 24 * 60;
const RETENTION: i64 = 14 * DAY;

/// The source type, the member of the result and of that member which name the source, and the
/// message.
fn event_of(op: &str) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    let cluster = |m| Some(("CLUSTER", "Cluster", "ClusterName", m));
    let parameters = |m| Some(("PARAMETER_GROUP", "ParameterGroup", "ParameterGroupName", m));
    let subnets = |m| Some(("SUBNET_GROUP", "SubnetGroup", "SubnetGroupName", m));
    match op {
        "CreateCluster" => cluster("Cluster created."),
        "UpdateCluster" => cluster("Cluster modified."),
        "DeleteCluster" => cluster("Cluster deleted."),
        "IncreaseReplicationFactor" => cluster("Nodes added to the cluster."),
        "DecreaseReplicationFactor" => cluster("Nodes removed from the cluster."),
        "RebootNode" => cluster("Node rebooted."),
        "CreateParameterGroup" => parameters("Parameter group created."),
        "UpdateParameterGroup" => parameters("Parameter group updated."),
        "CreateSubnetGroup" => subnets("Subnet group created."),
        "UpdateSubnetGroup" => subnets("Subnet group updated."),
        _ => None,
    }
}

impl Dax {
    pub(crate) fn note(&self, ctx: &RequestContext, op: &str, result: &Value) {
        let Some((source_type, wrap, field, message)) = event_of(op) else {
            return;
        };
        let Some(source) = result[wrap][field].as_str() else {
            return;
        };
        self.prune_events(ctx);
        // Events are listed by id: `Date` has whole seconds, which do not order them.
        let nanos = self.host.clock.now().unix_timestamp_nanos();
        let name = format!("{nanos:020}-{}", self.host.ids.uuid());
        let body = json!({
            "SourceName": source, "SourceType": source_type, "Message": message,
            "Date": self.host.clock.now().unix_timestamp(),
        });
        let target = CrudTarget {
            id: Dax::key(ctx, &name),
            name,
            parent: parent(ctx),
        };
        if let Err(e) = self.engine.create(&ctx.sandbox, EVENT, &target, body) {
            tracing::warn!("DAX event not recorded: {e}");
        }
    }

    /// Drops the events older than AWS keeps them.
    fn prune_events(&self, ctx: &RequestContext) {
        let oldest = self.host.clock.now().unix_timestamp() - RETENTION * 60;
        for r in self.engine.list(&ctx.sandbox, EVENT, &parent(ctx)) {
            if r.body["Date"].as_i64().is_some_and(|at| at < oldest) {
                self.engine.delete(&ctx.sandbox, EVENT, &r.id);
            }
        }
    }

    pub(crate) fn describe_events(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        self.prune_events(ctx);
        let invalid = |msg: &str| fault("InvalidParameterValueException", msg);
        let now = self.host.clock.now().unix_timestamp();
        let time = |key: &str| b[key].as_f64().map(|t| t as i64);
        let end = time("EndTime").unwrap_or(now);
        let minutes = b["Duration"].as_i64().unwrap_or(DAY).clamp(0, RETENTION);
        let start = time("StartTime")
            .unwrap_or(end - minutes * 60)
            .max(now - RETENTION * 60);
        let (name, source_type) = (str_of(b, "SourceName"), str_of(b, "SourceType"));
        if !name.is_empty() && source_type.is_empty() {
            return Err(invalid("SourceType is required with SourceName."));
        }
        let mut events: Vec<Value> = self
            .engine
            .list(&ctx.sandbox, EVENT, &parent(ctx))
            .into_iter()
            .map(|r| r.body)
            .filter(|e| {
                e["Date"]
                    .as_i64()
                    .is_some_and(|at| (start..=end).contains(&at))
                    && (source_type.is_empty() || e["SourceType"] == source_type)
                    && (name.is_empty() || str_of(e, "SourceName").eq_ignore_ascii_case(name))
            })
            .collect();
        events.sort_by_key(|e| e["Date"].as_i64());
        let max = b["MaxResults"].as_u64().unwrap_or(100);
        if !(20..=100).contains(&max) {
            return Err(invalid("MaxResults must be between 20 and 100."));
        }
        let first = match str_of(b, "NextToken") {
            "" => 0,
            t => t.parse().map_err(|_| invalid("Invalid NextToken."))?,
        };
        let next = first + max as usize;
        let mut out = json!({
            "Events": events.iter().skip(first).take(max as usize).collect::<Vec<_>>(),
        });
        if next < events.len() {
            out["NextToken"] = json!(next.to_string());
        }
        Ok(out)
    }
}
