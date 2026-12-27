//! Instance, cluster and table administration: MCLE's own records, mirrored onto the emulator
//! for the tables it has to hold.

use crate::backups::BACKUP;
use crate::profiles::PROFILE;
use crate::{invalid, Bigtable};
use mcle_cloud_gcp::emulator::{self, exists, not_found, update_mask as mask};
use mcle_cloud_gcp::{iam, ts};
use mcle_engine_dbserver::Endpoint;
use mcle_sdk::crud::CrudRecord;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, SandboxId};
use serde_json::{json, Map, Value};

pub(crate) const INSTANCE: &str = "bigtable_instance";
pub(crate) const CLUSTER: &str = "bigtable_cluster";
pub(crate) const TABLE: &str = "bigtable_table";
const OPERATION: &str = "bigtable_operation";
/// Consistency tokens handed out, with their table.
const TOKEN: &str = "bigtable_token";
/// The name each instance has on the emulator.
const ENGINE: &str = "bigtable_engine";

const TABLE_ADMIN: &str = "google.bigtable.admin.v2.BigtableTableAdmin";
pub(crate) const TYPES: &str = "type.googleapis.com/google.bigtable.admin.v2";
/// The most column families a table may have.
const MAX_FAMILIES: usize = 100;

/// `[a-z][-a-z0-9]*` of a length in `range`.
fn valid_id(id: &str, range: std::ops::RangeInclusive<usize>) -> bool {
    range.contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// A table or column family id.
fn valid_name(id: &str, max: usize) -> bool {
    (1..=max).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        && !id.starts_with(['-', '.'])
}

fn param<'a>(input: &'a OpInput, name: &str) -> &'a str {
    input.param(name).unwrap_or_default()
}

fn empty() -> OpOutput {
    OpOutput::json(json!({}))
}

impl Bigtable {
    /// A finished long-running operation, kept so that it can be read again.
    pub(crate) fn operation(
        &self,
        ctx: &RequestContext,
        resource: &str,
        response: (&str, &Value),
        metadata: (&str, Value),
    ) -> Result<OpOutput, CloudError> {
        let name = format!("operations/{resource}/operations/{}", self.host.ids.hex(16));
        let mut done = response.1.clone();
        done["@type"] = json!(format!("{TYPES}.{}", response.0));
        let mut meta = metadata.1;
        meta["@type"] = json!(format!("{TYPES}.{}", metadata.0));
        let body = json!({"name": name, "done": true, "metadata": meta, "response": done});
        let parent = format!("operations/{resource}");
        self.records
            .insert(&ctx.sandbox, OPERATION, "Operation", &parent, &name, body)
            .map(OpOutput::json)
    }

    pub(crate) fn now(&self) -> String {
        ts(self.host.clock.now())
    }

    fn cluster(&self, name: &str, sent: &Value) -> Result<Value, CloudError> {
        let location = sent["location"].as_str().unwrap_or_default();
        if location.split('/').count() != 4 || !location.contains("/locations/") {
            return Err(invalid(format!(
                "Invalid cluster location {location:?}: expected projects/{{project}}/locations/{{zone}}."
            )));
        }
        let nodes = sent["serveNodes"].as_i64().unwrap_or(1);
        if nodes < 0 {
            return Err(invalid("serve_nodes must not be negative"));
        }
        let mut body = json!({
            "name": name,
            "location": location,
            "state": "READY",
            "serveNodes": nodes.max(1),
            "defaultStorageType": sent["defaultStorageType"].as_str().unwrap_or("SSD"),
        });
        if sent["clusterConfig"].is_object() {
            body["clusterConfig"] = sent["clusterConfig"].clone();
        }
        Ok(body)
    }

    /// The name `instance` has on the emulator.
    fn engine_instance(&self, sb: &SandboxId, instance: &str) -> Result<String, CloudError> {
        let record = self.records.get(sb, ENGINE, "Instance", instance)?;
        let id = record.body["id"].as_str().unwrap_or_default().to_string();
        let project = instance.split('/').nth(1).unwrap_or_default();
        Ok(format!("projects/{project}/instances/{id}"))
    }

    /// Creates the table on the emulator unless this process already has, and answers its
    /// name there.
    pub(crate) async fn ensure_table(
        &self,
        ctx: &RequestContext,
        endpoint: &Endpoint,
        table: &CrudRecord,
    ) -> Result<String, CloudError> {
        let instance = self.engine_instance(&ctx.sandbox, &table.parent)?;
        let id = table.id.rsplit('/').next().unwrap_or_default();
        let engine = format!("{instance}/tables/{id}");
        let key = (ctx.sandbox.clone(), table.id.clone());
        if self.tracked().get(&key) == Some(&engine) {
            return Ok(engine);
        }
        let request = json!({
            "parent": instance,
            "tableId": id,
            "table": {"columnFamilies": table.body["columnFamilies"]},
        });
        let server = (endpoint.host.as_str(), endpoint.port);
        match self
            .grpc()?
            .unary(server, &format!("{TABLE_ADMIN}/CreateTable"), request)
            .await
        {
            Ok(_) => {}
            Err(e) if e.code == "ALREADY_EXISTS" => {}
            Err(e) => return Err(self.client_names(e, &instance, &table.parent)),
        }
        self.tracked().insert(key, engine.clone());
        Ok(engine)
    }

    async fn drop_table(&self, engine: &str) -> Result<(), CloudError> {
        let endpoint = self.endpoint().await?;
        let server = (endpoint.host.as_str(), endpoint.port);
        let method = format!("{TABLE_ADMIN}/DeleteTable");
        match self
            .grpc()?
            .unary(server, &method, json!({ "name": engine }))
            .await
        {
            Err(e) if e.code != "NOT_FOUND" => Err(e),
            _ => Ok(()),
        }
    }

    /// Drops from the emulator what a reset or an expired sandbox removed from the records.
    pub(crate) async fn sweep(&self) {
        let gone: Vec<_> = self
            .tracked()
            .iter()
            .filter(|((sb, name), engine)| {
                let instance = name.rsplit_once("/tables/").map_or("", |(i, _)| i);
                self.records.0.get(sb, TABLE, name).is_none()
                    || self
                        .engine_instance(sb, instance)
                        .map_or(true, |now| !engine.starts_with(&now))
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (key, engine) in gone {
            match self.drop_table(&engine).await {
                Ok(()) => {
                    self.tracked().remove(&key);
                }
                Err(e) => {
                    tracing::warn!("dropping {engine} from the emulator: {}", e.message);
                }
            }
        }
    }

    pub(crate) async fn admin(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let project = format!("projects/{}", param(input, "projectsId"));
        let instance = format!("{project}/instances/{}", param(input, "instancesId"));
        let cluster = format!("{instance}/clusters/{}", param(input, "clustersId"));
        let table = format!("{instance}/tables/{}", param(input, "tablesId"));
        let body = &input.body;

        if op.ends_with("IamPolicy") || op.ends_with(".testIamPermissions") {
            let resource = iam::resource_name(input);
            let (kind, what) = if op.contains(".tables.") {
                (TABLE, "Table")
            } else if op.contains(".backups.") {
                (BACKUP, "Backup")
            } else {
                (INSTANCE, "Instance")
            };
            self.records.get(sb, kind, what, &resource)?;
            return iam::serve_policy_op(&self.host, ctx, op, &resource, input)
                .unwrap_or_else(|| Err(CloudError::not_implemented("bigtable", op)));
        }

        Ok(match op {
            "projects.instances.create" => {
                let parent = project.clone();
                let id = body["instanceId"].as_str().unwrap_or_default();
                if !valid_id(id, 6..=33) {
                    return Err(invalid(format!(
                        "Invalid instance_id {id:?}: 6 to 33 lowercase letters, digits or hyphens, starting with a letter."
                    )));
                }
                let name = format!("{parent}/instances/{id}");
                let Some(clusters) = body["clusters"].as_object().filter(|c| !c.is_empty()) else {
                    return Err(invalid("At least one cluster is required."));
                };
                let mut built = Vec::new();
                for (cid, sent) in clusters {
                    if !valid_id(cid, 6..=30) {
                        return Err(invalid(format!("Invalid cluster_id {cid:?}.")));
                    }
                    let cname = format!("{name}/clusters/{cid}");
                    built.push((cname.clone(), self.cluster(&cname, sent)?));
                }
                let sent = &body["instance"];
                let record = json!({
                    "name": name,
                    "displayName": sent["displayName"].as_str().unwrap_or(id),
                    "state": "READY",
                    "type": sent["type"].as_str().filter(|t| *t != "TYPE_UNSPECIFIED").unwrap_or("PRODUCTION"),
                    "labels": sent["labels"].as_object().cloned().unwrap_or_default(),
                    "createTime": self.now(),
                });
                let record = self
                    .records
                    .insert(sb, INSTANCE, "Instance", &parent, &name, record)?;
                let engine = json!({ "id": emulator::engine_id(&self.host) });
                self.records
                    .insert(sb, ENGINE, "Instance", &parent, &name, engine)?;
                for (cname, cluster) in built {
                    self.records
                        .insert(sb, CLUSTER, "Cluster", &name, &cname, cluster)?;
                }
                self.default_profile(sb, &name)?;
                let meta = json!({"requestTime": self.now(), "finishTime": self.now()});
                self.operation(
                    ctx,
                    &name,
                    ("Instance", &record),
                    ("CreateInstanceMetadata", meta),
                )?
            }
            "projects.instances.get" => {
                OpOutput::json(self.records.get(sb, INSTANCE, "Instance", &instance)?.body)
            }
            "projects.instances.list" => {
                let all: Vec<Value> = self
                    .records
                    .children(sb, INSTANCE, &project)
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                OpOutput::json(json!({ "instances": all }))
            }
            "projects.instances.update" | "projects.instances.partialUpdateInstance" => {
                let partial = op.ends_with("partialUpdateInstance");
                let rec = self.records.get(sb, INSTANCE, "Instance", &instance)?;
                let fields = match partial {
                    true => mask(input),
                    false => ["displayName", "type", "labels"]
                        .iter()
                        .filter(|f| !body[**f].is_null())
                        .map(|f| f.to_string())
                        .collect(),
                };
                if fields.is_empty() {
                    return Err(invalid("update_mask must name a field"));
                }
                let mut updated = rec.body.clone();
                for f in fields {
                    match f.as_str() {
                        "displayName" | "type" => updated[&f] = body[&f].clone(),
                        "labels" => {
                            updated[&f] = json!(body[&f].as_object().cloned().unwrap_or_default());
                        }
                        other => return Err(invalid(format!("cannot update {other:?}"))),
                    }
                }
                let record = self.records.0.replace(sb, rec, updated)?.body;
                if partial {
                    let meta = json!({"requestTime": self.now(), "finishTime": self.now()});
                    self.operation(
                        ctx,
                        &instance,
                        ("Instance", &record),
                        ("UpdateInstanceMetadata", meta),
                    )?
                } else {
                    OpOutput::json(record)
                }
            }
            "projects.instances.delete" => {
                self.records.get(sb, INSTANCE, "Instance", &instance)?;
                let tables = self.records.children(sb, TABLE, &instance);
                if tables
                    .iter()
                    .any(|t| t.body["deletionProtection"] == json!(true))
                {
                    return Err(CloudError::new(
                        ErrorKind::InvalidArgument,
                        format!("Instance {instance} holds a table with deletion protection."),
                    )
                    .with_code("FAILED_PRECONDITION"));
                }
                if !self
                    .backups_of(sb, &format!("{instance}/clusters/-"))
                    .is_empty()
                {
                    return Err(invalid(format!(
                        "Instance {instance} still has backups. Delete them first."
                    ))
                    .with_code("FAILED_PRECONDITION"));
                }
                for t in tables {
                    self.records.0.delete(sb, TABLE, &t.id);
                }
                for p in self.records.children(sb, PROFILE, &instance) {
                    self.records.0.delete(sb, PROFILE, &p.id);
                }
                for c in self.records.children(sb, CLUSTER, &instance) {
                    self.records.0.delete(sb, CLUSTER, &c.id);
                }
                self.records.0.delete(sb, ENGINE, &instance);
                self.records.0.delete(sb, INSTANCE, &instance);
                // Its tables are no longer recorded, so they are dropped from the emulator.
                self.sweep().await;
                empty()
            }
            "projects.instances.clusters.create" => {
                self.records.get(sb, INSTANCE, "Instance", &instance)?;
                let id = input.query("clusterId").unwrap_or_default();
                if !valid_id(id, 6..=30) {
                    return Err(invalid(format!("Invalid cluster_id {id:?}.")));
                }
                let name = format!("{instance}/clusters/{id}");
                let record = self.cluster(&name, body)?;
                let record = self
                    .records
                    .insert(sb, CLUSTER, "Cluster", &instance, &name, record)?;
                let meta = json!({"requestTime": self.now(), "finishTime": self.now()});
                self.operation(
                    ctx,
                    &name,
                    ("Cluster", &record),
                    ("CreateClusterMetadata", meta),
                )?
            }
            "projects.instances.clusters.get" => {
                OpOutput::json(self.records.get(sb, CLUSTER, "Cluster", &cluster)?.body)
            }
            "projects.instances.clusters.list" => {
                // `-` asks for the clusters of every instance in the project.
                let all = match param(input, "instancesId") {
                    "-" => self
                        .records
                        .0
                        .list(sb, CLUSTER, &format!("{project}/instances/")),
                    _ => {
                        self.records.get(sb, INSTANCE, "Instance", &instance)?;
                        self.records.children(sb, CLUSTER, &instance)
                    }
                };
                let all: Vec<Value> = all.into_iter().map(|r| r.body).collect();
                OpOutput::json(json!({ "clusters": all }))
            }
            "projects.instances.clusters.update"
            | "projects.instances.clusters.partialUpdateCluster" => {
                let rec = self.records.get(sb, CLUSTER, "Cluster", &cluster)?;
                if op.ends_with("partialUpdateCluster") {
                    let fields = mask(input);
                    if fields.is_empty() {
                        return Err(invalid("update_mask must name a field"));
                    }
                    if let Some(other) = fields
                        .iter()
                        .find(|f| *f != "serveNodes" && !f.starts_with("clusterConfig"))
                    {
                        return Err(invalid(format!("cannot update {other:?}")));
                    }
                }
                let mut updated = rec.body.clone();
                if let Some(n) = body["serveNodes"].as_i64().filter(|n| *n > 0) {
                    updated["serveNodes"] = json!(n);
                }
                if body["clusterConfig"].is_object() {
                    updated["clusterConfig"] = body["clusterConfig"].clone();
                }
                let record = self.records.0.replace(sb, rec, updated)?.body;
                let meta = json!({"requestTime": self.now(), "finishTime": self.now()});
                let kind = if op.ends_with("partialUpdateCluster") {
                    "PartialUpdateClusterMetadata"
                } else {
                    "UpdateClusterMetadata"
                };
                self.operation(ctx, &cluster, ("Cluster", &record), (kind, meta))?
            }
            "projects.instances.clusters.delete" => {
                self.records.get(sb, CLUSTER, "Cluster", &cluster)?;
                if self.records.children(sb, CLUSTER, &instance).len() == 1 {
                    return Err(invalid("An instance must keep at least one cluster.")
                        .with_code("FAILED_PRECONDITION"));
                }
                if !self.backups_of(sb, &cluster).is_empty() {
                    return Err(invalid(format!(
                        "Cluster {cluster} still has backups. Delete them first."
                    ))
                    .with_code("FAILED_PRECONDITION"));
                }
                if let Some(p) = self.profile_routing_to(sb, &instance, param(input, "clustersId"))
                {
                    return Err(
                        invalid(format!("App profile {p} routes to cluster {cluster}."))
                            .with_code("FAILED_PRECONDITION"),
                    );
                }
                self.records.0.delete(sb, CLUSTER, &cluster);
                empty()
            }
            "projects.instances.tables.create" => self.create_table(ctx, &instance, body).await?,
            "projects.instances.tables.get" => {
                let mut t = self.records.get(sb, TABLE, "Table", &table)?.body;
                if input.query("view") == Some("NAME_ONLY") {
                    t = json!({"name": table});
                }
                OpOutput::json(t)
            }
            "projects.instances.tables.list" => {
                self.records.get(sb, INSTANCE, "Instance", &instance)?;
                let all: Vec<Value> = self
                    .records
                    .children(sb, TABLE, &instance)
                    .into_iter()
                    .map(|r| json!({"name": r.id}))
                    .collect();
                OpOutput::json(json!({ "tables": all }))
            }
            "projects.instances.tables.patch" => {
                let rec = self.records.get(sb, TABLE, "Table", &table)?;
                let fields = mask(input);
                if fields != ["deletionProtection"] {
                    return Err(invalid("only deletion_protection can be updated"));
                }
                let mut updated = rec.body.clone();
                updated["deletionProtection"] =
                    json!(body["deletionProtection"].as_bool().unwrap_or(false));
                let record = self.records.0.replace(sb, rec, updated)?.body;
                let meta = json!({"name": table, "startTime": self.now(), "endTime": self.now()});
                self.operation(
                    ctx,
                    &table,
                    ("Table", &record),
                    ("UpdateTableMetadata", meta),
                )?
            }
            "projects.instances.tables.delete" => {
                let rec = self.records.get(sb, TABLE, "Table", &table)?;
                if rec.body["deletionProtection"] == json!(true) {
                    return Err(
                        invalid(format!("Table {table} has deletion protection enabled."))
                            .with_code("FAILED_PRECONDITION"),
                    );
                }
                self.records.0.delete(sb, TABLE, &table);
                self.sweep().await;
                empty()
            }
            "projects.instances.tables.modifyColumnFamilies" => {
                self.modify_families(ctx, &table, body).await?
            }
            "projects.instances.tables.dropRowRange" => {
                let rec = self.records.get(sb, TABLE, "Table", &table)?;
                if body["rowKeyPrefix"].as_str().is_none_or(str::is_empty)
                    && body["deleteAllDataFromTable"] != json!(true)
                {
                    return Err(invalid(
                        "One of row_key_prefix and delete_all_data_from_table is required.",
                    ));
                }
                let endpoint = self.endpoint().await?;
                let engine = self.ensure_table(ctx, &endpoint, &rec).await?;
                let mut forwarded = body.clone();
                forwarded["name"] = json!(engine);
                let server = (endpoint.host.as_str(), endpoint.port);
                let method = format!("{TABLE_ADMIN}/DropRowRange");
                self.grpc()?
                    .unary(server, &method, forwarded)
                    .await
                    .map_err(|e| self.client_names(e, &engine, &table))?;
                empty()
            }
            "projects.instances.tables.generateConsistencyToken" => {
                self.records.get(sb, TABLE, "Table", &table)?;
                let token = format!("mcle-{}", self.host.ids.hex(16));
                let record = json!({ "table": table });
                self.records
                    .insert(sb, TOKEN, "Token", &table, &token, record)?;
                OpOutput::json(json!({ "consistencyToken": token }))
            }
            "projects.instances.tables.checkConsistency" => {
                self.records.get(sb, TABLE, "Table", &table)?;
                let token = body["consistencyToken"].as_str().unwrap_or_default();
                let issued = self.records.0.get(sb, TOKEN, token);
                if issued.is_none_or(|t| t.body["table"] != json!(table)) {
                    return Err(invalid(
                        "The consistency token was not issued for this table.",
                    ));
                }
                // One copy of the data, so a read sees every write.
                OpOutput::json(json!({"consistent": true}))
            }
            "operations.get" => {
                let name = param(input, "name");
                let name = match name.starts_with("operations/") {
                    true => name.to_string(),
                    false => format!("operations/{name}"),
                };
                OpOutput::json(self.records.get(sb, OPERATION, "Operation", &name)?.body)
            }
            "projects.locations.list" => {
                let zones = [
                    "us-central1-a",
                    "us-central1-b",
                    "us-east1-b",
                    "europe-west1-b",
                ];
                let all: Vec<Value> = zones
                    .iter()
                    .map(|z| json!({"name": format!("{project}/locations/{z}"), "locationId": z}))
                    .collect();
                OpOutput::json(json!({ "locations": all }))
            }
            _ if op.contains(".appProfiles.") => self.profile_op(ctx, op, input)?,
            _ if op.contains(".backups.") || op.ends_with(".tables.restore") => {
                self.backup_op(ctx, op, input).await?
            }
            _ => return Err(CloudError::not_implemented("bigtable", op)),
        })
    }

    pub(crate) async fn create_table(
        &self,
        ctx: &RequestContext,
        instance: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        self.records.get(sb, INSTANCE, "Instance", instance)?;
        let id = body["tableId"].as_str().unwrap_or_default();
        if !valid_name(id, 50) {
            return Err(invalid(format!("Invalid table_id {id:?}.")));
        }
        let name = format!("{instance}/tables/{id}");
        let sent = &body["table"];
        let mut families = Map::new();
        for (family, value) in sent["columnFamilies"].as_object().into_iter().flatten() {
            families.insert(family.clone(), column_family(family, value)?);
        }
        if families.len() > MAX_FAMILIES {
            return Err(invalid("Too many column families."));
        }
        if self.records.0.get(sb, TABLE, &name).is_some() {
            return Err(exists("Table", &name));
        }
        let mut record = json!({"name": name, "columnFamilies": families, "granularity": "MILLIS"});
        if sent["deletionProtection"] == json!(true) {
            record["deletionProtection"] = json!(true);
        }
        if self.active() {
            let endpoint = self.endpoint().await?;
            let engine_instance = self.engine_instance(sb, instance)?;
            let mut request = json!({
                "parent": engine_instance,
                "tableId": id,
                "table": {"columnFamilies": record["columnFamilies"]},
            });
            if body["initialSplits"].is_array() {
                request["initialSplits"] = body["initialSplits"].clone();
            }
            let server = (endpoint.host.as_str(), endpoint.port);
            let method = format!("{TABLE_ADMIN}/CreateTable");
            self.grpc()?
                .unary(server, &method, request)
                .await
                .map_err(|e| self.client_names(e, &engine_instance, instance))?;
            let engine = format!("{engine_instance}/tables/{id}");
            self.tracked().insert((sb.clone(), name.clone()), engine);
        }
        self.records
            .insert(sb, TABLE, "Table", instance, &name, record)
            .map(OpOutput::json)
    }

    async fn modify_families(
        &self,
        ctx: &RequestContext,
        table: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let rec = self.records.get(sb, TABLE, "Table", table)?;
        let mut families = rec.body["columnFamilies"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let modifications = body["modifications"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if modifications.is_empty() {
            return Err(invalid("No modifications were given."));
        }
        for m in &modifications {
            let id = m["id"].as_str().unwrap_or_default();
            if m["create"].is_object() {
                if families.contains_key(id) {
                    return Err(exists("Column family", id));
                }
                families.insert(id.into(), column_family(id, &m["create"])?);
            } else if m["update"].is_object() {
                if !families.contains_key(id) {
                    return Err(not_found("Column family", id));
                }
                families.insert(id.into(), column_family(id, &m["update"])?);
            } else if m["drop"] == json!(true) {
                if families.remove(id).is_none() {
                    return Err(not_found("Column family", id));
                }
            } else {
                return Err(invalid(
                    "A modification creates, updates or drops a family.",
                ));
            }
        }
        if families.len() > MAX_FAMILIES {
            return Err(invalid("Too many column families."));
        }
        if self.active() {
            let endpoint = self.endpoint().await?;
            let engine = self.ensure_table(ctx, &endpoint, &rec).await?;
            let request = json!({"name": engine, "modifications": modifications});
            let server = (endpoint.host.as_str(), endpoint.port);
            let method = format!("{TABLE_ADMIN}/ModifyColumnFamilies");
            self.grpc()?
                .unary(server, &method, request)
                .await
                .map_err(|e| self.client_names(e, &engine, table))?;
        }
        let mut updated = rec.body.clone();
        updated["columnFamilies"] = Value::Object(families);
        Ok(OpOutput::json(
            self.records.0.replace(sb, rec, updated)?.body,
        ))
    }
}

fn column_family(id: &str, sent: &Value) -> Result<Value, CloudError> {
    if !valid_name(id, 64) {
        return Err(invalid(format!("Invalid column family id {id:?}.")));
    }
    let mut family = Map::new();
    if sent["gcRule"].is_object() {
        family.insert("gcRule".into(), sent["gcRule"].clone());
    }
    Ok(Value::Object(family))
}
