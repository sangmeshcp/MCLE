#![forbid(unsafe_code)]

//! Amazon MSK's control plane. A cluster is a record; its bootstrap brokers are MCLE's Kafka
//! listener.

#[path = "../gen/mod.rs"]
pub mod gen;

mod extra;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};
use time::format_description::well_known::Rfc3339;

const MAX_CLUSTERS: usize = 100;
const MAX_BROKERS: u64 = 90;
/// Members of a provisioned cluster that are stored and described as given.
const KEPT: [&str; 4] = [
    "brokerNodeGroupInfo",
    "encryptionInfo",
    "enhancedMonitoring",
    "storageMode",
];

pub struct Kafka {
    host: Host,
    clusters: Store<Value>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Kafka {
        host: host.clone(),
        clusters: Store::new(host.state.clone(), "kafka-clusters"),
        lock: Mutex::new(()),
    })
}

fn bad(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("BadRequestException")
}

fn missing() -> CloudError {
    CloudError::not_found("The requested cluster does not exist.").with_code("NotFoundException")
}

fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn key(ctx: &RequestContext, name: &str) -> String {
    let (account, region) = location(ctx);
    format!("{account}/{region}/{name}")
}

/// Whether a setting that MCLE cannot honour is switched on anywhere in `v`.
fn enabled(v: &Value, depth: usize) -> bool {
    match v {
        _ if depth > 6 => true,
        Value::Object(o) => o.iter().any(|(k, v)| {
            (k == "enabled" || k == "enabledInBroker") && *v == json!(true) || enabled(v, depth + 1)
        }),
        _ => false,
    }
}

fn add_tags(into: &mut Map<String, Value>, tags: &Value) -> Result<(), CloudError> {
    for (k, v) in tags.as_object().into_iter().flatten() {
        if !(1..=128).contains(&k.len()) || v.as_str().is_none_or(|v| v.len() > 256) {
            return Err(bad("invalid tag"));
        }
        into.insert(k.clone(), v.clone());
    }
    if into.len() > 50 {
        return Err(bad("a cluster can have at most 50 tags"));
    }
    Ok(())
}

/// Refuses members that would change how the listener admits or reports clients. Allowing
/// unauthenticated clients is what it does anyway.
pub(crate) fn no_listener_change(b: &Value, members: &[&str]) -> Result<(), CloudError> {
    for member in members {
        let mut rest = b[*member].clone();
        if let Some(o) = rest.as_object_mut() {
            o.remove("unauthenticated");
        }
        if enabled(&rest, 0) {
            return Err(bad(format!("MCLE does not support {member} on a cluster")));
        }
    }
    Ok(())
}

/// A provisioned cluster's settings from a request, checked.
fn provisioned(b: &Value) -> Result<Value, CloudError> {
    let unsupported = |m: &str| Err(bad(format!("MCLE does not support {m} on a cluster")));
    for member in ["configurationInfo", "rebalancing"] {
        if !b[member].is_null() {
            return unsupported(member);
        }
    }
    no_listener_change(
        b,
        &["clientAuthentication", "openMonitoring", "loggingInfo"],
    )?;
    let group = &b["brokerNodeGroupInfo"];
    if group["connectivityInfo"]["publicAccess"]["type"]
        .as_str()
        .is_some_and(|t| t != "DISABLED")
    {
        return unsupported("public access");
    }
    let subnets = group["clientSubnets"].as_array().map_or(0, Vec::len);
    if group["instanceType"].as_str().is_none_or(str::is_empty) || !(1..=16).contains(&subnets) {
        return Err(bad(
            "brokerNodeGroupInfo needs instanceType and clientSubnets",
        ));
    }
    let brokers = b["numberOfBrokerNodes"]
        .as_u64()
        .filter(|n| (1..=MAX_BROKERS).contains(n))
        .ok_or_else(|| bad("numberOfBrokerNodes must be between 1 and 90"))?;
    let version = b["kafkaVersion"]
        .as_str()
        .filter(|v| {
            v.len() <= 32
                && v.starts_with(|c: char| c.is_ascii_digit())
                && v.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
        })
        .ok_or_else(|| bad("kafkaVersion is required"))?;
    let mut out = json!({
        "numberOfBrokerNodes": brokers,
        "currentBrokerSoftwareInfo": {"kafkaVersion": version},
        "enhancedMonitoring": "DEFAULT",
        "storageMode": "LOCAL",
    });
    for member in KEPT {
        if !b[member].is_null() {
            out[member] = b[member].clone();
        }
    }
    Ok(out)
}

impl Kafka {
    fn create(&self, ctx: &RequestContext, b: &Value, v2: bool) -> Result<Value, CloudError> {
        let name = b["clusterName"].as_str().unwrap_or_default();
        let valid = (1..=64).contains(&name.len())
            && name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-');
        if !valid {
            return Err(bad("clusterName must be 1 to 64 letters, digits or '-'"));
        }
        if v2 && !b["serverless"].is_null() {
            return Err(bad("MCLE does not support serverless clusters"));
        }
        let settings = provisioned(if v2 { &b["provisioned"] } else { b })?;
        let mut tags = Map::new();
        add_tags(&mut tags, &b["tags"])?;

        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let existing = self.clusters.list(&ctx.sandbox, &key(ctx, ""));
        if existing.iter().any(|(_, c)| c["clusterName"] == name) {
            return Err(
                CloudError::conflict(format!("A cluster named {name} already exists."))
                    .with_code("ConflictException"),
            );
        }
        if existing.len() >= MAX_CLUSTERS {
            return Err(bad("too many clusters"));
        }
        let (account, region) = location(ctx);
        let id = self.host.ids.uuid();
        let arn = format!("arn:aws:kafka:{region}:{account}:cluster/{name}/{id}-1");
        let cluster = json!({
            "clusterArn": arn,
            "clusterName": name,
            "creationTime": self.host.clock.now().format(&Rfc3339).unwrap_or_default(),
            "currentVersion": "K3AEGXETSR30VB",
            "state": "ACTIVE",
            "provisioned": settings,
            "tags": tags,
        });
        self.clusters.put(&ctx.sandbox, &key(ctx, name), &cluster)?;
        let mut out = json!({"clusterArn": arn, "clusterName": name, "state": "CREATING"});
        if v2 {
            out["clusterType"] = json!("PROVISIONED");
        }
        Ok(out)
    }

    fn load(&self, ctx: &RequestContext, arn: &str) -> Result<(String, Value), CloudError> {
        let name = arn.split('/').nth(1).unwrap_or_default();
        let k = key(ctx, name);
        self.clusters
            .get(&ctx.sandbox, &k)
            .filter(|c| c["clusterArn"] == arn)
            .map(|c| (k, c))
            .ok_or_else(missing)
    }

    /// A cluster as the first version of the API describes it, or as the second does.
    fn view(cluster: &Value, v2: bool) -> Value {
        let mut out = cluster.clone();
        if v2 {
            out["clusterType"] = json!("PROVISIONED");
            return out;
        }
        if let Some(o) = out.as_object_mut() {
            if let Some(Value::Object(settings)) = o.remove("provisioned") {
                o.extend(settings);
            }
        }
        out
    }

    fn list(&self, ctx: &RequestContext, input: &OpInput, v2: bool) -> Result<Value, CloudError> {
        let limit = match input.query("maxResults") {
            None => 100,
            Some(v) => v
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=100).contains(n))
                .ok_or_else(|| bad("maxResults must be between 1 and 100"))?,
        };
        let prefix = input.query("clusterNameFilter").unwrap_or_default();
        let after = input.query("nextToken").unwrap_or_default();
        let mut found = self
            .clusters
            .list(&ctx.sandbox, &key(ctx, ""))
            .into_iter()
            .map(|(_, c)| c)
            .filter(|c| {
                let name = c["clusterName"].as_str().unwrap_or_default();
                name > after && name.starts_with(prefix)
            });
        let page: Vec<Value> = found.by_ref().take(limit).collect();
        let mut out = json!({
            "clusterInfoList": page.iter().map(|c| Self::view(c, v2)).collect::<Vec<_>>()
        });
        if found.next().is_some() {
            out["nextToken"] = page
                .last()
                .map_or(Value::Null, |c| c["clusterName"].clone());
        }
        Ok(out)
    }

    fn brokers(&self) -> Result<Value, CloudError> {
        let at = mcle_wire_kafka::listening(&self.host).ok_or_else(|| {
            CloudError::invalid("MCLE's Kafka listener is not running")
                .with_code("ServiceUnavailableException")
        })?;
        let mut out = json!({"bootstrapBrokerString": at.address});
        if at.tls {
            out["bootstrapBrokerStringTls"] = json!(at.address);
        }
        Ok(out)
    }

    fn change_tags(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        add: bool,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let (k, mut c) = self.load(ctx, input.param("ResourceArn").unwrap_or_default())?;
        let mut tags = c["tags"].as_object().cloned().unwrap_or_default();
        if add {
            add_tags(&mut tags, &input.body["tags"])?;
        } else {
            for (_, v) in input.query.iter().filter(|(k, _)| k == "tagKeys") {
                tags.remove(v);
            }
        }
        c["tags"] = Value::Object(tags);
        self.clusters.put(&ctx.sandbox, &k, &c)?;
        Ok(json!({}))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Kafka {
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
        let arn = input.param("ClusterArn").unwrap_or_default();
        if let Some(done) = self.extra(ctx, meta.name, &input) {
            return done.map(OpOutput::json);
        }
        let out = match meta.name {
            "CreateCluster" => self.create(ctx, &input.body, false),
            "CreateClusterV2" => self.create(ctx, &input.body, true),
            "DescribeCluster" => self
                .load(ctx, arn)
                .map(|(_, c)| json!({"clusterInfo": Self::view(&c, false)})),
            "DescribeClusterV2" => self
                .load(ctx, arn)
                .map(|(_, c)| json!({"clusterInfo": Self::view(&c, true)})),
            "DeleteCluster" => {
                let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
                let (k, _) = self.load(ctx, arn)?;
                self.clusters.delete(&ctx.sandbox, &k);
                Ok(json!({"clusterArn": arn, "state": "DELETING"}))
            }
            "GetBootstrapBrokers" => {
                self.load(ctx, arn)?;
                self.brokers()
            }
            "ListClusters" => self.list(ctx, &input, false),
            "ListClustersV2" => self.list(ctx, &input, true),
            "TagResource" => self.change_tags(ctx, &input, true),
            "UntagResource" => self.change_tags(ctx, &input, false),
            "ListTagsForResource" => self
                .load(ctx, input.param("ResourceArn").unwrap_or_default())
                .map(|(_, c)| json!({"tags": c["tags"]})),
            name => Err(CloudError::not_implemented("kafka", name)),
        }?;
        Ok(OpOutput::json(out))
    }
}
