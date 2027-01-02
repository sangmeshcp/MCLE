//! Configurations, cluster updates and the operations that record them.

use crate::{bad, location, missing, Kafka, MAX_BROKERS};
use mcle_sdk::{CloudError, OpInput, RequestContext, Store};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;

const VERSIONS: [(&str, &str); 6] = [
    ("2.8.1", "ACTIVE"),
    ("3.4.0", "ACTIVE"),
    ("3.5.1", "ACTIVE"),
    ("3.6.0", "ACTIVE"),
    ("3.7.x", "ACTIVE"),
    ("3.8.x", "ACTIVE"),
];

impl Kafka {
    fn now(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    fn configurations(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "kafka-configurations")
    }

    fn operations(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "kafka-operations")
    }

    fn scoped(ctx: &RequestContext, rest: &str) -> String {
        let (account, region) = location(ctx);
        format!("{account}/{region}/{rest}")
    }

    fn configuration(&self, ctx: &RequestContext, arn: &str) -> Result<Value, CloudError> {
        self.configurations()
            .get(&ctx.sandbox, &Self::scoped(ctx, arn))
            .ok_or_else(|| {
                // The message the Terraform provider takes to mean the configuration is gone.
                bad("Configuration ARN does not exist.")
            })
    }

    fn summary(stored: &Value) -> Value {
        let mut out = stored.clone();
        let latest = stored["revisions"]
            .as_array()
            .and_then(|r| r.last())
            .cloned();
        if let Some(o) = out.as_object_mut() {
            o.remove("revisions");
            let mut latest = latest.unwrap_or_default();
            if let Some(l) = latest.as_object_mut() {
                l.remove("serverProperties");
            }
            o.insert("latestRevision".into(), latest);
        }
        out
    }

    fn configuration_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let body = &input.body;
        let properties = || {
            body["serverProperties"]
                .as_str()
                .filter(|p| !p.is_empty())
                .ok_or_else(|| bad("serverProperties is required"))
        };
        if op == "CreateConfiguration" {
            let name = body["name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .ok_or_else(|| bad("name is required"))?;
            let taken = self
                .configurations()
                .list(&ctx.sandbox, &Self::scoped(ctx, ""))
                .iter()
                .any(|(_, c)| c["name"] == name);
            if taken {
                return Err(CloudError::conflict(format!(
                    "A configuration named {name} already exists."
                ))
                .with_code("ConflictException"));
            }
            let (account, region) = location(ctx);
            let arn = format!(
                "arn:aws:kafka:{region}:{account}:configuration/{name}/{}-1",
                self.host.ids.uuid()
            );
            let now = self.now();
            let stored = json!({"arn": arn, "name": name, "creationTime": now, "state": "ACTIVE",
                "description": body["description"].as_str().unwrap_or_default(),
                "kafkaVersions": body["kafkaVersions"].as_array().cloned().unwrap_or_default(),
                "revisions": [{"revision": 1, "creationTime": now,
                    "description": body["description"].as_str().unwrap_or_default(),
                    "serverProperties": properties()?}]});
            self.configurations()
                .put(&ctx.sandbox, &Self::scoped(ctx, &arn), &stored)?;
            return Ok(Self::summary(&stored));
        }
        if op == "ListConfigurations" {
            let all: Vec<Value> = self
                .configurations()
                .list(&ctx.sandbox, &Self::scoped(ctx, ""))
                .iter()
                .map(|(_, c)| Self::summary(c))
                .collect();
            return Ok(json!({ "configurations": all }));
        }
        let arn = input.param("Arn").unwrap_or_default();
        let mut stored = self.configuration(ctx, arn)?;
        let mut revisions = stored["revisions"].as_array().cloned().unwrap_or_default();
        Ok(match op {
            "DescribeConfiguration" => Self::summary(&stored),
            "UpdateConfiguration" => {
                let revision = json!({"revision": revisions.len() + 1, "creationTime": self.now(),
                    "description": body["description"].as_str().unwrap_or_default(),
                    "serverProperties": properties()?});
                revisions.push(revision);
                stored["revisions"] = json!(revisions);
                self.configurations()
                    .put(&ctx.sandbox, &Self::scoped(ctx, arn), &stored)?;
                json!({"arn": arn, "latestRevision": Self::summary(&stored)["latestRevision"]})
            }
            "DeleteConfiguration" => {
                self.configurations()
                    .delete(&ctx.sandbox, &Self::scoped(ctx, arn));
                json!({"arn": arn, "state": "DELETING"})
            }
            "ListConfigurationRevisions" => {
                for r in &mut revisions {
                    if let Some(o) = r.as_object_mut() {
                        o.remove("serverProperties");
                    }
                }
                json!({ "revisions": revisions })
            }
            _ => {
                let wanted = input
                    .param("Revision")
                    .and_then(|r| r.parse::<u64>().ok())
                    .unwrap_or(0);
                let mut found = revisions
                    .into_iter()
                    .find(|r| r["revision"] == wanted)
                    .ok_or_else(|| {
                        CloudError::not_found("The requested revision does not exist.")
                            .with_code("NotFoundException")
                    })?;
                found["arn"] = json!(arn);
                found
            }
        })
    }

    /// Applies one change to a cluster's record; it is complete when the call returns.
    fn update(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let arn = input.param("ClusterArn").unwrap_or_default();
        let body = &input.body;
        let (key, mut cluster) = self.load(ctx, arn)?;
        if body["currentVersion"] != cluster["currentVersion"] {
            return Err(bad(
                "The current version of the cluster does not match currentVersion.",
            ));
        }
        let before = cluster["provisioned"].clone();
        let settings = &mut cluster["provisioned"];
        let kind = match op {
            "UpdateBrokerCount" => {
                let brokers = body["targetNumberOfBrokerNodes"]
                    .as_u64()
                    .filter(|n| (1..=MAX_BROKERS).contains(n))
                    .ok_or_else(|| bad("targetNumberOfBrokerNodes must be between 1 and 90"))?;
                if Some(brokers) <= settings["numberOfBrokerNodes"].as_u64() {
                    return Err(bad("The number of brokers can only be increased."));
                }
                settings["numberOfBrokerNodes"] = json!(brokers);
                "INCREASE_BROKER_COUNT"
            }
            "UpdateBrokerType" => {
                let target = body["targetInstanceType"]
                    .as_str()
                    .filter(|t| !t.is_empty());
                settings["brokerNodeGroupInfo"]["instanceType"] =
                    json!(target.ok_or_else(|| bad("targetInstanceType is required"))?);
                "UPDATE_BROKER_TYPE"
            }
            "UpdateBrokerStorage" => {
                let size = body["targetBrokerEBSVolumeInfo"][0]["volumeSizeGB"]
                    .as_u64()
                    .ok_or_else(|| bad("targetBrokerEBSVolumeInfo needs volumeSizeGB"))?;
                settings["brokerNodeGroupInfo"]["storageInfo"]["ebsStorageInfo"]["volumeSize"] =
                    json!(size);
                "UPDATE_BROKER_STORAGE"
            }
            "UpdateStorage" => {
                if let Some(size) = body["volumeSizeGB"].as_u64() {
                    settings["brokerNodeGroupInfo"]["storageInfo"]["ebsStorageInfo"]
                        ["volumeSize"] = json!(size);
                }
                if let Some(mode) = body["storageMode"].as_str() {
                    if !matches!(mode, "LOCAL" | "TIERED") {
                        return Err(bad("storageMode must be LOCAL or TIERED"));
                    }
                    settings["storageMode"] = json!(mode);
                }
                if !body["provisionedThroughput"].is_null() {
                    return Err(bad("MCLE does not support provisionedThroughput"));
                }
                "UPDATE_STORAGE"
            }
            "UpdateMonitoring" => {
                crate::no_listener_change(body, &["openMonitoring", "loggingInfo"])?;
                for k in ["enhancedMonitoring", "openMonitoring", "loggingInfo"] {
                    if !body[k].is_null() {
                        settings[k] = body[k].clone();
                    }
                }
                "UPDATE_MONITORING"
            }
            "UpdateSecurity" => {
                crate::no_listener_change(body, &["clientAuthentication"])?;
                for k in ["clientAuthentication", "encryptionInfo"] {
                    if !body[k].is_null() {
                        settings[k] = body[k].clone();
                    }
                }
                "UPDATE_SECURITY"
            }
            "UpdateConnectivity" => {
                let info = &body["connectivityInfo"];
                let public = info["publicAccess"]["type"].as_str();
                if public.is_some_and(|t| t != "DISABLED") {
                    return Err(bad("MCLE does not support public access on a cluster"));
                }
                crate::no_listener_change(body, &["connectivityInfo"])?;
                if !info.is_null() {
                    settings["brokerNodeGroupInfo"]["connectivityInfo"] = info.clone();
                }
                "UPDATE_CONNECTIVITY"
            }
            _ => {
                let version = body["targetKafkaVersion"].as_str().unwrap_or_default();
                if !VERSIONS.iter().any(|v| v.0 == version) || !body["configurationInfo"].is_null()
                {
                    return Err(bad(
                        "MCLE takes a listed targetKafkaVersion and no configurationInfo",
                    ));
                }
                settings["currentBrokerSoftwareInfo"]["kafkaVersion"] = json!(version);
                "UPDATE_CLUSTER_KAFKA_VERSION"
            }
        };
        let after = cluster["provisioned"].clone();
        cluster["currentVersion"] =
            json!(format!("K{}", self.host.ids.alnum(13).to_ascii_uppercase()));
        self.clusters.put(&ctx.sandbox, &key, &cluster)?;
        let operation = format!(
            "{}/{}",
            arn.replacen(":cluster/", ":cluster-operation/", 1),
            self.host.ids.uuid()
        );
        let record = json!({"clusterArn": arn, "operationArn": operation, "operationType": kind,
            "operationState": "UPDATE_COMPLETE", "creationTime": self.now(), "endTime": self.now(),
            "sourceClusterInfo": before, "targetClusterInfo": after});
        self.operations()
            .put(&ctx.sandbox, &Self::scoped(ctx, &operation), &record)?;
        Ok(json!({"clusterArn": arn, "clusterOperationArn": operation}))
    }

    fn operation_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let v2 = op.ends_with("V2");
        let shown = |o: &Value| {
            let mut out = o.clone();
            if v2 {
                out["clusterType"] = json!("PROVISIONED");
                out["startTime"] = o["creationTime"].clone();
            }
            out
        };
        if op.starts_with("List") {
            let arn = input.param("ClusterArn").unwrap_or_default();
            self.load(ctx, arn)?;
            let all: Vec<Value> = self
                .operations()
                .list(&ctx.sandbox, &Self::scoped(ctx, ""))
                .iter()
                .filter(|(_, o)| o["clusterArn"] == arn)
                .map(|(_, o)| shown(o))
                .collect();
            return Ok(json!({ "clusterOperationInfoList": all }));
        }
        let arn = input.param("ClusterOperationArn").unwrap_or_default();
        let found = self
            .operations()
            .get(&ctx.sandbox, &Self::scoped(ctx, arn))
            .ok_or_else(missing)?;
        Ok(json!({ "clusterOperationInfo": shown(&found) }))
    }

    fn nodes(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let (_, cluster) = self.load(ctx, input.param("ClusterArn").unwrap_or_default())?;
        let settings = &cluster["provisioned"];
        let group = &settings["brokerNodeGroupInfo"];
        let subnets = group["clientSubnets"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let endpoint = mcle_wire_kafka::listening(&self.host).map(|l| l.address);
        let nodes: Vec<Value> = (0..settings["numberOfBrokerNodes"].as_u64().unwrap_or(0))
            .map(|n| {
                json!({"nodeType": "BROKER", "instanceType": group["instanceType"],
                    "brokerNodeInfo": {"brokerId": n + 1,
                        "clientSubnet": subnets.get(n as usize % subnets.len().max(1)).cloned().unwrap_or_default(),
                        "endpoints": endpoint.iter().collect::<Vec<_>>(),
                        "currentBrokerSoftwareInfo": settings["currentBrokerSoftwareInfo"]}})
            })
            .collect();
        Ok(json!({ "nodeInfoList": nodes }))
    }

    /// `None` when `op` is not one of these.
    pub(crate) fn extra(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<Value, CloudError>> {
        Some(match op {
            "CreateConfiguration"
            | "DescribeConfiguration"
            | "DescribeConfigurationRevision"
            | "ListConfigurations"
            | "ListConfigurationRevisions"
            | "UpdateConfiguration"
            | "DeleteConfiguration" => self.configuration_op(ctx, op, input),
            "UpdateBrokerCount"
            | "UpdateBrokerType"
            | "UpdateBrokerStorage"
            | "UpdateClusterKafkaVersion"
            | "UpdateStorage"
            | "UpdateMonitoring"
            | "UpdateSecurity"
            | "UpdateConnectivity" => self.update(ctx, op, input),
            "DescribeClusterOperation"
            | "DescribeClusterOperationV2"
            | "ListClusterOperations"
            | "ListClusterOperationsV2" => self.operation_op(ctx, op, input),
            "ListNodes" => self.nodes(ctx, input),
            "ListKafkaVersions" => {
                let versions: Vec<Value> = VERSIONS
                    .iter()
                    .map(|(v, s)| json!({"version": v, "status": s}))
                    .collect();
                Ok(json!({ "kafkaVersions": versions }))
            }
            _ => return None,
        })
    }
}
