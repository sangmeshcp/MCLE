#![forbid(unsafe_code)]
//! S3 Files: file systems on S3 buckets, their mount targets, access points, policies and
//! synchronization settings, as records. Nothing can be mounted.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::targets;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

const FS: &str = "fs";
const MOUNT: &str = "fsmt";
const POINT: &str = "fsap";

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(S3Files {
        host: host.clone(),
        records: Store::new(host.state.clone(), "s3files"),
        crud: CrudEngine::new(host),
        lock: Mutex::new(()),
    })
}

struct S3Files {
    host: Host,
    /// Keys are `{account}/{region}/{fs|fsmt|fsap}/{id}`.
    records: Store<Value>,
    /// Read for the EC2 subnets mount targets name.
    crud: CrudEngine,
    lock: Mutex<()>,
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("ResourceNotFoundException")
}

fn conflict(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, message.into()).with_code("ConflictException")
}

fn required<'a>(b: &'a Value, member: &str) -> Result<&'a str, CloudError> {
    b[member]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{member} is required")))
}

struct Place {
    sb: SandboxId,
    account: String,
    region: String,
    prefix: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Self {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Place {
            sb: ctx.sandbox.clone(),
            prefix: format!("{account}/{region}"),
            account,
            region,
        }
    }

    fn fs_arn(&self, id: &str) -> String {
        format!(
            "arn:aws:s3files:{}:{}:file-system/{id}",
            self.region, self.account
        )
    }
}

fn tags_of(given: &Value) -> Result<Vec<Value>, CloudError> {
    let mut out: Vec<Value> = Vec::new();
    for t in given.as_array().into_iter().flatten() {
        let key = required(t, "key")?;
        out.retain(|o| o["key"] != key);
        out.push(json!({"key": key, "value": t["value"].as_str().unwrap_or_default()}));
    }
    if out.len() > 50 {
        return Err(invalid("A resource takes up to 50 tags"));
    }
    Ok(out)
}

fn named(record: &mut Value) {
    let name = record["tags"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["key"] == "Name")
        .map(|t| t["value"].clone());
    if let (Some(name), Some(o)) = (name, record.as_object_mut()) {
        o.insert("name".into(), name);
    }
}

fn view(record: &Value) -> Value {
    let mut out = record.clone();
    named(&mut out);
    if let Some(m) = out.as_object_mut() {
        m.retain(|k, _| !k.starts_with('_'));
    }
    out
}

/// The id of a resource given as its id or ARN.
fn tail(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

fn page(input: &OpInput, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let size = match input.query("maxResults") {
        None => 100,
        Some(n) => n
            .parse()
            .ok()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| invalid("maxResults must be from 1 to 100"))?,
    };
    let start: usize = match input.query("nextToken") {
        None => 0,
        Some(t) => t.parse().map_err(|_| invalid("Invalid nextToken"))?,
    };
    let total = items.len();
    let taken: Vec<Value> = items.into_iter().skip(start).take(size).collect();
    let end = start + taken.len();
    let mut out = json!({ member: taken });
    if end < total {
        out["nextToken"] = json!(end.to_string());
    }
    Ok(out)
}

impl S3Files {
    fn all(&self, p: &Place, kind: &str) -> Vec<Value> {
        self.records
            .list(&p.sb, &format!("{}/{kind}/", p.prefix))
            .into_iter()
            .map(|(_, r)| r)
            .collect()
    }

    fn load(&self, p: &Place, kind: &str, id: &str) -> Result<Value, CloudError> {
        self.records
            .get(&p.sb, &format!("{}/{kind}/{}", p.prefix, tail(id)))
            .ok_or_else(|| missing(format!("{id} was not found")))
    }

    fn save(&self, p: &Place, kind: &str, id: &str, record: &Value) -> Result<(), CloudError> {
        let key = format!("{}/{kind}/{}", p.prefix, tail(id));
        self.records.put(&p.sb, &key, record)
    }

    fn remove(&self, p: &Place, kind: &str, id: &str) {
        self.records
            .delete(&p.sb, &format!("{}/{kind}/{}", p.prefix, tail(id)));
    }

    fn new_id(&self, kind: &str) -> String {
        format!(
            "{kind}-{}",
            self.host.ids.pick_alphabet(17, b"0123456789abcdef")
        )
    }

    fn create_file_system(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        let bucket = required(b, "bucket")?;
        let role = required(b, "roleArn")?;
        if let Some(token) = b["clientToken"].as_str() {
            if let Some(made) = self.all(p, FS).iter().find(|f| f["clientToken"] == token) {
                return Ok(view(made));
            }
        }
        let id = self.new_id(FS);
        let mut record = json!({
            "fileSystemId": id,
            "fileSystemArn": p.fs_arn(&id),
            "bucket": bucket,
            "roleArn": role,
            "ownerId": p.account,
            "status": "available",
            "creationTime": self.host.clock.now().unix_timestamp(),
            "tags": tags_of(&b["tags"])?,
        });
        for m in ["prefix", "kmsKeyId", "clientToken"] {
            if !b[m].is_null() {
                record[m] = b[m].clone();
            }
        }
        self.save(p, FS, &id, &record)?;
        Ok(view(&record))
    }

    fn create_mount_target(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        let fs = self.load(p, FS, required(b, "fileSystemId")?)?;
        let subnet = required(b, "subnetId")?;
        let found = self
            .crud
            .get(&p.sb, "subnet", &format!("{}/{subnet}", p.prefix))
            .ok_or_else(|| missing(format!("The subnet {subnet} does not exist")))?;
        let zone = found.body["AvailabilityZone"].clone();
        if self
            .all(p, MOUNT)
            .iter()
            .any(|m| m["fileSystemId"] == fs["fileSystemId"] && m["_zone"] == zone)
        {
            return Err(conflict(
                "The file system already has a mount target in this Availability Zone",
            ));
        }
        let id = self.new_id(MOUNT);
        let mut record = json!({
            "mountTargetId": id,
            "fileSystemId": fs["fileSystemId"],
            "subnetId": subnet,
            "vpcId": found.body["VpcId"],
            "ownerId": p.account,
            "status": "available",
            "securityGroups": b["securityGroups"].as_array().cloned().unwrap_or_default(),
            "_zone": zone,
        });
        for m in ["ipv4Address", "ipv6Address"] {
            if !b[m].is_null() {
                record[m] = b[m].clone();
            }
        }
        self.save(p, MOUNT, &id, &record)?;
        Ok(view(&record))
    }

    fn create_access_point(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        let fs = self.load(p, FS, required(b, "fileSystemId")?)?;
        if let Some(token) = b["clientToken"].as_str() {
            if let Some(made) = self
                .all(p, POINT)
                .iter()
                .find(|a| a["clientToken"] == token)
            {
                return Ok(view(made));
            }
        }
        let id = self.new_id(POINT);
        let arn = format!(
            "{}/access-point/{id}",
            fs["fileSystemArn"].as_str().unwrap_or_default()
        );
        let mut record = json!({
            "accessPointId": id,
            "accessPointArn": arn,
            "fileSystemId": fs["fileSystemId"],
            "clientToken": b["clientToken"].as_str().unwrap_or(&id),
            "ownerId": p.account,
            "status": "available",
            "tags": tags_of(&b["tags"])?,
        });
        for m in ["posixUser", "rootDirectory"] {
            if !b[m].is_null() {
                record[m] = b[m].clone();
            }
        }
        self.save(p, POINT, &id, &record)?;
        Ok(view(&record))
    }

    /// The taggable resource an id or ARN names.
    fn tagged(&self, p: &Place, id: &str) -> Result<(&'static str, Value), CloudError> {
        let kind = if tail(id).starts_with("fsap-") {
            POINT
        } else {
            FS
        };
        Ok((kind, self.load(p, kind, id)?))
    }

    fn call(&self, p: &Place, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let b = &input.body;
        let param =
            |name: &str| mcle_sdk::util::percent_decode(input.param(name).unwrap_or_default());
        let fs = param("fileSystemId");
        let mount = param("mountTargetId");
        let point = param("accessPointId");
        let resource = param("resourceId");
        Ok(match op {
            "CreateFileSystem" => self.create_file_system(p, b)?,
            "GetFileSystem" => view(&self.load(p, FS, &fs)?),
            "ListFileSystems" => {
                let bucket = input.query("bucket");
                let found = self
                    .all(p, FS)
                    .iter()
                    .filter(|f| bucket.is_none_or(|b| f["bucket"] == b))
                    .map(view)
                    .collect();
                page(input, "fileSystems", found)?
            }
            "DeleteFileSystem" => {
                let record = self.load(p, FS, &fs)?;
                let id = record["fileSystemId"].clone();
                for kind in [MOUNT, POINT] {
                    if self.all(p, kind).iter().any(|r| r["fileSystemId"] == id) {
                        return Err(conflict(
                            "The file system still has mount targets or access points",
                        ));
                    }
                }
                self.remove(p, FS, &fs);
                json!({})
            }
            "CreateMountTarget" => self.create_mount_target(p, b)?,
            "GetMountTarget" => view(&self.load(p, MOUNT, &mount)?),
            "UpdateMountTarget" => {
                let mut record = self.load(p, MOUNT, &mount)?;
                record["securityGroups"] = json!(b["securityGroups"]
                    .as_array()
                    .ok_or_else(|| invalid("securityGroups is required"))?);
                self.save(p, MOUNT, &mount, &record)?;
                view(&record)
            }
            "DeleteMountTarget" => {
                self.load(p, MOUNT, &mount)?;
                self.remove(p, MOUNT, &mount);
                json!({})
            }
            "ListMountTargets" | "ListAccessPoints" => {
                let kind = if op == "ListMountTargets" {
                    MOUNT
                } else {
                    POINT
                };
                let of = input.query("fileSystemId").map(tail);
                let only = match input.query("accessPointId") {
                    Some(id) => Some(self.load(p, POINT, id)?["fileSystemId"].clone()),
                    None => None,
                };
                let found = self
                    .all(p, kind)
                    .iter()
                    .filter(|r| of.is_none_or(|id| r["fileSystemId"] == id))
                    .filter(|r| only.as_ref().is_none_or(|id| r["fileSystemId"] == *id))
                    .map(view)
                    .collect();
                let member = if kind == MOUNT {
                    "mountTargets"
                } else {
                    "accessPoints"
                };
                page(input, member, found)?
            }
            "CreateAccessPoint" => self.create_access_point(p, b)?,
            "GetAccessPoint" => view(&self.load(p, POINT, &point)?),
            "DeleteAccessPoint" => {
                self.load(p, POINT, &point)?;
                self.remove(p, POINT, &point);
                json!({})
            }
            "PutFileSystemPolicy" => {
                let mut record = self.load(p, FS, &fs)?;
                let policy = required(b, "policy")?;
                serde_json::from_str::<Map<String, Value>>(policy)
                    .ok()
                    .filter(|d| d.contains_key("Statement"))
                    .ok_or_else(|| invalid("The policy is not a policy document"))?;
                record["_policy"] = json!(policy);
                self.save(p, FS, &fs, &record)?;
                json!({})
            }
            "GetFileSystemPolicy" => {
                let record = self.load(p, FS, &fs)?;
                if record["_policy"].is_null() {
                    return Err(missing("The file system has no policy"));
                }
                json!({"fileSystemId": record["fileSystemId"], "policy": record["_policy"]})
            }
            "DeleteFileSystemPolicy" => {
                let mut record = self.load(p, FS, &fs)?;
                record["_policy"] = Value::Null;
                self.save(p, FS, &fs, &record)?;
                json!({})
            }
            "PutSynchronizationConfiguration" => {
                let mut record = self.load(p, FS, &fs)?;
                let current = record["_sync"]["latestVersionNumber"].as_u64().unwrap_or(0);
                if b["latestVersionNumber"]
                    .as_u64()
                    .is_some_and(|v| v != current)
                {
                    return Err(conflict("The synchronization configuration has changed"));
                }
                for m in ["importDataRules", "expirationDataRules"] {
                    if !b[m].is_array() {
                        return Err(invalid(format!("{m} is required")));
                    }
                }
                record["_sync"] = json!({
                    "latestVersionNumber": current + 1,
                    "importDataRules": b["importDataRules"],
                    "expirationDataRules": b["expirationDataRules"],
                });
                self.save(p, FS, &fs, &record)?;
                json!({})
            }
            "GetSynchronizationConfiguration" => {
                let record = self.load(p, FS, &fs)?;
                if record["_sync"].is_null() {
                    return Err(missing("No synchronization configuration has been set"));
                }
                record["_sync"].clone()
            }
            "ListTagsForResource" => {
                let (_, record) = self.tagged(p, &resource)?;
                let tags = record["tags"].as_array().cloned().unwrap_or_default();
                page(input, "tags", tags)?
            }
            "TagResource" | "UntagResource" => {
                let (kind, mut record) = self.tagged(p, &resource)?;
                let mut tags = record["tags"].as_array().cloned().unwrap_or_default();
                if op == "TagResource" {
                    tags.extend(b["tags"].as_array().cloned().unwrap_or_default());
                } else {
                    for (k, v) in &input.query {
                        if k == "tagKeys" {
                            tags.retain(|t| t["key"] != v.as_str());
                        }
                    }
                }
                record["tags"] = json!(tags_of(&json!(tags))?);
                self.save(p, kind, &resource, &record)?;
                json!({})
            }
            other => return Err(CloudError::not_implemented("s3files", other)),
        })
    }

    /// The bucket must exist, as the caller sees it.
    async fn check_bucket(&self, ctx: &RequestContext, arn: &str) -> Result<(), CloudError> {
        let bucket = arn
            .strip_prefix("arn:aws:s3:::")
            .ok_or_else(|| invalid("bucket must be a bucket ARN"))?;
        let mut head = targets::Call::new("s3", "HeadBucket", Value::Null);
        head.path.push(("Bucket".into(), bucket.into()));
        let who = targets::As {
            sandbox: &ctx.sandbox,
            principal: ctx.principal.clone(),
            origin: targets::resource_id(arn),
            depth: 1,
        };
        let found = targets::invoke(&self.host, who, arn, head).await;
        match found {
            Ok(out) if targets::undelivered(&out).is_none() => Ok(()),
            _ => Err(missing(format!("The bucket {bucket} was not found"))),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for S3Files {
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
        if meta.name == "CreateFileSystem" {
            let role = required(&input.body, "roleArn")?;
            targets::pass_role(&self.host, ctx, role, "elasticfilesystem.amazonaws.com").await?;
            self.check_bucket(ctx, required(&input.body, "bucket")?)
                .await?;
        }
        self.call(&Place::of(ctx), meta.name, &input)
            .map(OpOutput::json)
    }
}
