#![forbid(unsafe_code)]

//! S3 Glacier: vaults, archives (kept by the object engine), multipart uploads and retrieval
//! jobs. A job is complete as soon as it is started.

#[path = "../gen/mod.rs"]
pub mod gen;
mod hash;

use hash::{tree_hash, CHUNK};
use mcle_cloud_aws::targets::{self, Call};
use mcle_engine_object::{Conditions, NewObject, ObjectEngine, ObjectError, Versioning};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CloudId, Host, OpId, OpInput, OpMeta, OpOutput, Principal,
    RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use time::format_description::well_known::Rfc3339;

const EVENTS: [&str; 2] = ["ArchiveRetrievalCompleted", "InventoryRetrievalCompleted"];

#[derive(Clone, Default, Serialize, Deserialize)]
struct Vault {
    created: String,
    tags: BTreeMap<String, String>,
    policy: Option<String>,
    notifications: Option<Value>,
    last_inventory: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Archive {
    id: String,
    description: String,
    created: String,
    size: u64,
    hash: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Upload {
    id: String,
    description: String,
    created: String,
    part_size: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    /// As `DescribeJob` answers it.
    description: Value,
    /// An inventory as it stood when the job started.
    inventory: Option<String>,
}

pub struct Glacier {
    host: Host,
    objects: ObjectEngine,
    vaults: Store<Vault>,
    archives: Store<Archive>,
    uploads: Store<Upload>,
    jobs: Store<Job>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let s = host.state.clone();
    Arc::new(Glacier {
        host: host.clone(),
        objects: ObjectEngine::new(host),
        vaults: Store::new(s.clone(), "glacier-vaults"),
        archives: Store::new(s.clone(), "glacier-archives"),
        uploads: Store::new(s.clone(), "glacier-uploads"),
        jobs: Store::new(s, "glacier-jobs"),
        lock: Mutex::new(()),
    })
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidParameterValueException")
}

fn required(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("MissingParameterValueException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("ResourceNotFoundException")
}

fn stored(e: ObjectError) -> CloudError {
    CloudError::internal(format!("object store: {e:?}"))
}

fn check_description(d: &str) -> Result<String, CloudError> {
    if d.len() > 1024 || !d.bytes().all(|b| (32..127).contains(&b)) {
        return Err(invalid(
            "the description is up to 1024 printable ASCII characters",
        ));
    }
    Ok(d.to_string())
}

/// An empty answer with a status and headers.
fn empty(status: u16, headers: &[(&str, String)]) -> OpOutput {
    OpOutput {
        status,
        headers: headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        body: Body::Empty,
    }
}

/// `bytes a-b` or `a-b`, both ends included.
fn range_of(text: &str) -> Option<(u64, u64)> {
    let text = text.strip_prefix("bytes").unwrap_or(text);
    let text = text.trim_start_matches([' ', '=']);
    let (a, b) = text.split('/').next()?.split_once('-')?;
    let (a, b) = (a.parse().ok()?, b.parse().ok()?);
    (a <= b).then_some((a, b))
}

struct Req<'a> {
    ctx: &'a RequestContext,
    input: &'a OpInput,
    account: String,
    region: String,
}

impl Req<'_> {
    fn param(&self, name: &str) -> &str {
        self.input.param(name).unwrap_or_default()
    }

    fn arn(&self, vault: &str) -> String {
        format!(
            "arn:aws:glacier:{}:{}:vaults/{vault}",
            self.region, self.account
        )
    }

    /// The prefix of a vault's records.
    fn prefix(&self, vault: &str) -> String {
        format!("{}/{}/{vault}/", self.account, self.region)
    }

    fn bucket(&self, vault: &str) -> String {
        format!("glacier/{}/{}/{vault}", self.account, self.region)
    }

    fn location(&self, rest: &str) -> String {
        format!("/{}/vaults/{rest}", self.account)
    }

    /// A page of `items` under `member`, by the `limit` and `marker` parameters.
    fn page(&self, items: Vec<Value>, member: &str, most: usize) -> Result<Value, CloudError> {
        let from = match self.input.query("marker") {
            None => 0,
            Some(m) => m
                .parse::<usize>()
                .ok()
                .filter(|n| *n <= items.len())
                .ok_or_else(|| invalid("Invalid marker"))?,
        };
        let size = match self.input.query("limit") {
            None => most,
            Some(l) => l
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=most).contains(n))
                .ok_or_else(|| invalid(format!("limit is between 1 and {most}")))?,
        };
        let total = items.len();
        let mut out = json!({ "Marker": null });
        out[member] = items.into_iter().skip(from).take(size).collect();
        if from + size < total {
            out["Marker"] = json!((from + size).to_string());
        }
        Ok(out)
    }
}

impl Glacier {
    fn now(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    fn vault(&self, r: &Req) -> Result<(String, Vault), CloudError> {
        let name = r.param("vaultName").to_string();
        let key = r.prefix(&name);
        let vault = self
            .vaults
            .get(&r.ctx.sandbox, &key)
            .ok_or_else(|| missing(format!("Vault not found for ARN: {}", r.arn(&name))))?;
        Ok((name, vault))
    }

    fn save(&self, r: &Req, name: &str, vault: &Vault) -> Result<(), CloudError> {
        self.vaults.put(&r.ctx.sandbox, &r.prefix(name), vault)?;
        Ok(())
    }

    fn archives_of(&self, r: &Req, vault: &str) -> Vec<Archive> {
        self.archives
            .list(&r.ctx.sandbox, &r.prefix(vault))
            .into_iter()
            .map(|(_, a)| a)
            .collect()
    }

    fn vault_json(&self, r: &Req, name: &str, v: &Vault) -> Value {
        let archives = self.archives_of(r, name);
        json!({
            "VaultARN": r.arn(name),
            "VaultName": name,
            "CreationDate": v.created,
            "LastInventoryDate": v.last_inventory,
            "NumberOfArchives": archives.len(),
            "SizeInBytes": archives.iter().map(|a| a.size).sum::<u64>(),
        })
    }

    /// Keeps `data` as a new archive, checked against the caller's tree hash.
    fn store_archive(
        &self,
        r: &Req,
        vault: &str,
        data: Vec<u8>,
        description: String,
    ) -> Result<OpOutput, CloudError> {
        let hash = tree_hash(&data);
        match r.input.header("x-amz-sha256-tree-hash") {
            None => return Err(required("x-amz-sha256-tree-hash is required")),
            Some(given) if !given.eq_ignore_ascii_case(&hash) => {
                return Err(invalid(format!(
                    "Checksum mismatch: expected {hash}, got {given}"
                )))
            }
            Some(_) => {}
        }
        let id = self.host.ids.alnum(138);
        let archive = Archive {
            id: id.clone(),
            description,
            created: self.now(),
            size: data.len() as u64,
            hash: hash.clone(),
        };
        let object = NewObject {
            data,
            etag: hash.clone(),
            ..NewObject::default()
        };
        self.objects
            .put(
                &r.ctx.sandbox,
                &r.bucket(vault),
                &id,
                object,
                Versioning::Unversioned,
                &Conditions::default(),
            )
            .map_err(stored)?;
        let key = format!("{}{id}", r.prefix(vault));
        self.archives.put(&r.ctx.sandbox, &key, &archive)?;
        Ok(empty(
            201,
            &[
                ("Location", r.location(&format!("{vault}/archives/{id}"))),
                ("x-amz-archive-id", id),
                ("x-amz-sha256-tree-hash", hash),
            ],
        ))
    }

    fn upload(&self, r: &Req, vault: &str) -> Result<Upload, CloudError> {
        let id = r.param("uploadId");
        self.uploads
            .get(&r.ctx.sandbox, &format!("{}{id}", r.prefix(vault)))
            .ok_or_else(|| missing(format!("The multipart upload {id} does not exist")))
    }

    fn end_upload(&self, r: &Req, vault: &str, id: &str) {
        let sb = &r.ctx.sandbox;
        let _ = self.objects.abort_upload(sb, &r.bucket(vault), id);
        self.uploads.delete(sb, &format!("{}{id}", r.prefix(vault)));
    }

    fn upload_json(r: &Req, vault: &str, u: &Upload) -> Value {
        json!({
            "MultipartUploadId": u.id,
            "VaultARN": r.arn(vault),
            "ArchiveDescription": u.description,
            "PartSizeInBytes": u.part_size,
            "CreationDate": u.created,
        })
    }

    fn multipart(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let (vault, _) = self.vault(r)?;
        let sb = &r.ctx.sandbox;
        let bucket = r.bucket(&vault);
        Ok(match op {
            "InitiateMultipartUpload" => {
                let part_size = r
                    .input
                    .header("x-amz-part-size")
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|n| n.is_power_of_two() && (1..=4096).contains(&(n / CHUNK as u64)))
                    .ok_or_else(|| {
                        invalid("x-amz-part-size is a power of two from 1 MiB to 4 GiB")
                    })?;
                let description = check_description(
                    r.input
                        .header("x-amz-archive-description")
                        .unwrap_or_default(),
                )?;
                let engine = self
                    .objects
                    .create_upload(sb, &bucket, "archive", Value::Null)
                    .map_err(stored)?;
                let upload = Upload {
                    id: engine.id.clone(),
                    description,
                    created: self.now(),
                    part_size,
                };
                let key = format!("{}{}", r.prefix(&vault), engine.id);
                self.uploads.put(sb, &key, &upload)?;
                empty(
                    201,
                    &[
                        (
                            "Location",
                            r.location(&format!("{vault}/multipart-uploads/{}", engine.id)),
                        ),
                        ("x-amz-multipart-upload-id", engine.id),
                    ],
                )
            }
            "UploadMultipartPart" => {
                let upload = self.upload(r, &vault)?;
                let (start, end) = r
                    .input
                    .header("content-range")
                    .and_then(range_of)
                    .ok_or_else(|| required("Content-Range is required"))?;
                let length = r.input.raw.len() as u64;
                if start % upload.part_size != 0
                    || end - start + 1 != length
                    || length > upload.part_size
                    || start / upload.part_size >= 10_000
                {
                    return Err(invalid(
                        "Content-Range does not match the part size and the body",
                    ));
                }
                let hash = tree_hash(&r.input.raw);
                if r.input
                    .header("x-amz-sha256-tree-hash")
                    .is_some_and(|h| !h.eq_ignore_ascii_case(&hash))
                {
                    return Err(invalid("Checksum mismatch"));
                }
                let number = (start / upload.part_size) as u32 + 1;
                self.objects
                    .put_part(
                        sb,
                        &bucket,
                        &upload.id,
                        number,
                        r.input.raw.to_vec(),
                        hash.clone(),
                    )
                    .map_err(stored)?;
                empty(204, &[("x-amz-sha256-tree-hash", hash)])
            }
            "CompleteMultipartUpload" => {
                let upload = self.upload(r, &vault)?;
                let parts = self
                    .objects
                    .upload(sb, &bucket, &upload.id)
                    .map_err(stored)?
                    .parts;
                let size = r
                    .input
                    .header("x-amz-archive-size")
                    .and_then(|s| s.parse::<u64>().ok())
                    .ok_or_else(|| required("x-amz-archive-size is required"))?;
                let mut data = Vec::new();
                let count = parts.len();
                for (i, (number, part)) in parts.into_iter().enumerate() {
                    let short = part.data.len() as u64 != upload.part_size;
                    if number as usize != i + 1 || (short && i + 1 != count) {
                        return Err(invalid("a part of the archive is missing"));
                    }
                    data.extend_from_slice(&part.data);
                }
                if data.len() as u64 != size {
                    return Err(invalid(format!(
                        "the parts hold {} bytes, not {size}",
                        data.len()
                    )));
                }
                let out = self.store_archive(r, &vault, data, upload.description.clone())?;
                self.end_upload(r, &vault, &upload.id);
                out
            }
            "AbortMultipartUpload" => {
                let upload = self.upload(r, &vault)?;
                self.end_upload(r, &vault, &upload.id);
                empty(204, &[])
            }
            "ListMultipartUploads" => {
                let all = self
                    .uploads
                    .list(sb, &r.prefix(&vault))
                    .into_iter()
                    .map(|(_, u)| Self::upload_json(r, &vault, &u))
                    .collect();
                OpOutput::json(r.page(all, "UploadsList", 50)?)
            }
            _ => {
                let upload = self.upload(r, &vault)?;
                let parts = self
                    .objects
                    .upload(sb, &bucket, &upload.id)
                    .map_err(stored)?
                    .parts
                    .into_iter()
                    .map(|(number, p)| {
                        let start = u64::from(number - 1) * upload.part_size;
                        let end = start + (p.data.len() as u64).saturating_sub(1);
                        json!({
                            "RangeInBytes": format!("{start}-{end}"),
                            "SHA256TreeHash": p.etag,
                        })
                    })
                    .collect();
                let mut out = r.page(parts, "Parts", 50)?;
                for (k, v) in Self::upload_json(r, &vault, &upload)
                    .as_object()
                    .into_iter()
                    .flatten()
                {
                    out[k] = v.clone();
                }
                OpOutput::json(out)
            }
        })
    }

    /// Starts a job, which is complete at once, and says what to tell its topic.
    fn initiate(&self, r: &Req) -> Result<(OpOutput, Option<(String, Value)>), CloudError> {
        let (vault, mut record) = self.vault(r)?;
        let p = &r.input.body;
        let sb = &r.ctx.sandbox;
        let id = self.host.ids.alnum(92);
        let now = self.now();
        let text = |m: &str| p[m].as_str().filter(|s| !s.is_empty());
        let mut d = json!({
            "JobId": id,
            "JobDescription": text("Description"),
            "VaultARN": r.arn(&vault),
            "CreationDate": now,
            "Completed": true,
            "CompletionDate": now,
            "StatusCode": "Succeeded",
            "StatusMessage": "Succeeded",
        });
        if let Some(topic) = text("SNSTopic") {
            if !topic.starts_with("arn:aws:sns:") {
                return Err(invalid("SNSTopic must be a topic ARN"));
            }
            d["SNSTopic"] = json!(topic);
        }
        let mut inventory = None;
        let event = match text("Type") {
            Some("archive-retrieval") => {
                let wanted = text("ArchiveId").ok_or_else(|| required("ArchiveId is required"))?;
                let archive = self
                    .archives
                    .get(sb, &format!("{}{wanted}", r.prefix(&vault)))
                    .ok_or_else(|| missing(format!("The archive {wanted} was not found")))?;
                let tier = text("Tier").unwrap_or("Standard");
                if !["Expedited", "Standard", "Bulk"].contains(&tier) {
                    return Err(invalid(format!("Invalid tier {tier}")));
                }
                let (start, end) = match text("RetrievalByteRange") {
                    None => (0, archive.size.saturating_sub(1)),
                    Some(range) => {
                        let chunk = CHUNK as u64;
                        range_of(range)
                            .filter(|(a, b)| {
                                a % chunk == 0
                                    && *b < archive.size
                                    && ((b + 1) % chunk == 0 || b + 1 == archive.size)
                            })
                            .ok_or_else(|| invalid("RetrievalByteRange must be megabyte aligned"))?
                    }
                };
                d["Action"] = json!("ArchiveRetrieval");
                d["ArchiveId"] = json!(wanted);
                d["ArchiveSizeInBytes"] = json!(archive.size);
                d["ArchiveSHA256TreeHash"] = json!(archive.hash);
                d["Tier"] = json!(tier);
                d["RetrievalByteRange"] = json!(format!("{start}-{end}"));
                if start == 0 && end + 1 >= archive.size {
                    d["SHA256TreeHash"] = json!(archive.hash);
                }
                EVENTS[0]
            }
            Some("inventory-retrieval") => {
                let format = text("Format").unwrap_or("JSON");
                if !["JSON", "CSV"].contains(&format) {
                    return Err(invalid("Format is JSON or CSV"));
                }
                if !p["InventoryRetrievalParameters"].is_null() {
                    return Err(invalid("MCLE does not support ranged inventory retrieval"));
                }
                let archives = self.archives_of(r, &vault);
                let output = if format == "JSON" {
                    let list: Vec<Value> = archives
                        .iter()
                        .map(|a| {
                            json!({
                                "ArchiveId": a.id,
                                "ArchiveDescription": a.description,
                                "CreationDate": a.created,
                                "Size": a.size,
                                "SHA256TreeHash": a.hash,
                            })
                        })
                        .collect();
                    json!({ "VaultARN": r.arn(&vault), "InventoryDate": now, "ArchiveList": list })
                        .to_string()
                } else {
                    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
                    let mut csv = "ArchiveId,ArchiveDescription,CreationDate,Size,SHA256TreeHash\n"
                        .to_string();
                    for a in &archives {
                        csv.push_str(&format!(
                            "{},{},{},{},{}\n",
                            a.id,
                            quote(&a.description),
                            a.created,
                            a.size,
                            a.hash
                        ));
                    }
                    csv
                };
                d["Action"] = json!("InventoryRetrieval");
                d["InventorySizeInBytes"] = json!(output.len());
                d["InventoryRetrievalParameters"] = json!({ "Format": format });
                inventory = Some(output);
                record.last_inventory = Some(now.clone());
                self.save(r, &vault, &record)?;
                EVENTS[1]
            }
            Some("select") => return Err(invalid("MCLE does not support select jobs")),
            _ => return Err(invalid("Type is archive-retrieval or inventory-retrieval")),
        };
        if !p["OutputLocation"].is_null() {
            return Err(invalid("MCLE does not support OutputLocation"));
        }
        let mut owed = None;
        let configured = record.notifications.as_ref().and_then(|n| {
            n["Events"]
                .as_array()?
                .iter()
                .any(|e| e == event)
                .then(|| n["SNSTopic"].as_str())?
        });
        if let Some(topic) = text("SNSTopic").or(configured) {
            let mut message = d.clone();
            message["JobId"] = json!(id);
            owed = Some((topic.to_string(), message));
        }
        let job = Job {
            description: d,
            inventory,
        };
        self.jobs
            .put(sb, &format!("{}{id}", r.prefix(&vault)), &job)?;
        let out = empty(
            202,
            &[
                ("Location", r.location(&format!("{vault}/jobs/{id}"))),
                ("x-amz-job-id", id),
            ],
        );
        Ok((out, owed))
    }

    async fn notify(&self, r: &Req<'_>, topic: &str, message: &Value) {
        let call = Call::new(
            "sns",
            "Publish",
            json!({ "TopicArn": topic, "Message": message.to_string() }),
        );
        let who = targets::As {
            sandbox: &r.ctx.sandbox,
            principal: Principal {
                cloud: Some(CloudId::AWS),
                id: "glacier.amazonaws.com".into(),
                kind: "service".into(),
                access_key: None,
                account: Some(r.account.clone()),
                region: None,
                claims: json!({ "service": "glacier" }),
            },
            origin: targets::resource_id(&r.arn(r.param("vaultName"))),
            depth: 1,
        };
        // Glacier drops a notification its topic refuses.
        let _ = targets::invoke(&self.host, who, topic, call).await;
    }

    fn job(&self, r: &Req, vault: &str) -> Result<Job, CloudError> {
        let id = r.param("jobId");
        self.jobs
            .get(&r.ctx.sandbox, &format!("{}{id}", r.prefix(vault)))
            .ok_or_else(|| missing(format!("The job ID was not found: {id}")))
    }

    fn output(&self, r: &Req) -> Result<OpOutput, CloudError> {
        let (vault, _) = self.vault(r)?;
        let job = self.job(r, &vault)?;
        let d = &job.description;
        let mut headers = vec![("Accept-Ranges".to_string(), "bytes".to_string())];
        let (data, kind) = match job.inventory {
            Some(text) => {
                let kind = match d["InventoryRetrievalParameters"]["Format"] == "CSV" {
                    true => "text/csv",
                    false => "application/json",
                };
                (text.into_bytes(), kind)
            }
            None => {
                let id = d["ArchiveId"].as_str().unwrap_or_default();
                let version = self
                    .objects
                    .get(&r.ctx.sandbox, &r.bucket(&vault), id, None)
                    .map_err(|_| missing("the archive was deleted"))?;
                let (a, b) = d["RetrievalByteRange"]
                    .as_str()
                    .and_then(range_of)
                    .unwrap_or((0, version.size().saturating_sub(1)));
                let end = ((b + 1) as usize).min(version.data.len());
                let data = version.data[(a as usize).min(end)..end].to_vec();
                let description = self
                    .archives
                    .get(&r.ctx.sandbox, &format!("{}{id}", r.prefix(&vault)))
                    .map(|a| a.description)
                    .unwrap_or_default();
                headers.push(("x-amz-archive-description".into(), description));
                (data, "application/octet-stream")
            }
        };
        let total = data.len() as u64;
        let mut status = 200;
        let mut data = data;
        let whole = match r.input.header("range") {
            None => true,
            Some(range) => {
                let (a, b) = range_of(range)
                    .filter(|(a, _)| *a < total)
                    .ok_or_else(|| invalid("Invalid Range"))?;
                let b = b.min(total - 1);
                data = data[a as usize..=b as usize].to_vec();
                status = 206;
                headers.push(("Content-Range".into(), format!("bytes {a}-{b}/{total}")));
                let chunk = CHUNK as u64;
                a % chunk == 0 && ((b + 1) % chunk == 0 || b + 1 == total)
            }
        };
        // Glacier answers a tree hash only for a range that starts and ends on a chunk.
        if whole && d["Action"] == "ArchiveRetrieval" {
            headers.push(("x-amz-sha256-tree-hash".into(), tree_hash(&data)));
        }
        Ok(OpOutput {
            status,
            headers,
            body: Body::Bytes {
                content_type: kind.into(),
                data: data.into(),
            },
        })
    }

    fn run(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let sb = &r.ctx.sandbox;
        let body = &r.input.body;
        Ok(match op {
            "CreateVault" => {
                let name = r.param("vaultName");
                let ok = (1..=255).contains(&name.len())
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c));
                if !ok {
                    return Err(invalid(format!("Invalid vault name: {name}")));
                }
                if self.vaults.get(sb, &r.prefix(name)).is_none() {
                    let vault = Vault {
                        created: self.now(),
                        ..Vault::default()
                    };
                    self.save(r, name, &vault)?;
                }
                empty(201, &[("Location", r.location(name))])
            }
            "DescribeVault" => {
                let (name, v) = self.vault(r)?;
                OpOutput::json(self.vault_json(r, &name, &v))
            }
            "ListVaults" => {
                let prefix = format!("{}/{}/", r.account, r.region);
                let all = self
                    .vaults
                    .list(sb, &prefix)
                    .into_iter()
                    .map(|(k, v)| {
                        let name = k[prefix.len()..].trim_end_matches('/');
                        self.vault_json(r, name, &v)
                    })
                    .collect();
                OpOutput::json(r.page(all, "VaultList", 1000)?)
            }
            "DeleteVault" => {
                let (name, _) = self.vault(r)?;
                if !self.archives_of(r, &name).is_empty() {
                    return Err(invalid(format!(
                        "Vault not empty or recently written to: {}",
                        r.arn(&name)
                    )));
                }
                for (k, u) in self.uploads.list(sb, &r.prefix(&name)) {
                    self.end_upload(r, &name, &u.id);
                    self.uploads.delete(sb, &k);
                }
                for (k, _) in self.jobs.list(sb, &r.prefix(&name)) {
                    self.jobs.delete(sb, &k);
                }
                self.vaults.delete(sb, &r.prefix(&name));
                empty(204, &[])
            }
            "UploadArchive" => {
                let (vault, _) = self.vault(r)?;
                let description = check_description(
                    r.input
                        .header("x-amz-archive-description")
                        .unwrap_or_default(),
                )?;
                self.store_archive(r, &vault, r.input.raw.to_vec(), description)?
            }
            "DeleteArchive" => {
                let (vault, _) = self.vault(r)?;
                let id = r.param("archiveId");
                let key = format!("{}{id}", r.prefix(&vault));
                if self.archives.delete(sb, &key).is_some() {
                    self.objects
                        .delete(sb, &r.bucket(&vault), id, None, Versioning::Unversioned)
                        .map_err(stored)?;
                }
                empty(204, &[])
            }
            "DescribeJob" => {
                let (vault, _) = self.vault(r)?;
                OpOutput::json(self.job(r, &vault)?.description)
            }
            "ListJobs" => {
                let (vault, _) = self.vault(r)?;
                let completed = r.input.query("completed");
                let status = r.input.query("statuscode");
                let jobs = self
                    .jobs
                    .list(sb, &r.prefix(&vault))
                    .into_iter()
                    .map(|(_, j)| j.description)
                    // Every job here has completed and succeeded.
                    .filter(|_| completed != Some("false"))
                    .filter(|_| status.is_none_or(|s| s == "Succeeded"))
                    .collect();
                OpOutput::json(r.page(jobs, "JobList", 1000)?)
            }
            "GetJobOutput" => self.output(r)?,
            "SetVaultNotifications" => {
                let (name, mut v) = self.vault(r)?;
                let topic = body["SNSTopic"].as_str().unwrap_or_default();
                if !topic.starts_with("arn:aws:sns:") {
                    return Err(invalid("SNSTopic must be a topic ARN"));
                }
                let events = body["Events"]
                    .as_array()
                    .filter(|e| !e.is_empty())
                    .ok_or_else(|| required("Events is required"))?;
                if events
                    .iter()
                    .any(|e| !e.as_str().is_some_and(|e| EVENTS.contains(&e)))
                {
                    return Err(invalid("Invalid event"));
                }
                v.notifications = Some(json!({ "SNSTopic": topic, "Events": events }));
                self.save(r, &name, &v)?;
                empty(204, &[])
            }
            "GetVaultNotifications" => {
                let (_, v) = self.vault(r)?;
                OpOutput::json(
                    v.notifications.ok_or_else(|| {
                        missing("No notification configuration is set for the vault")
                    })?,
                )
            }
            "DeleteVaultNotifications" => {
                let (name, mut v) = self.vault(r)?;
                v.notifications = None;
                self.save(r, &name, &v)?;
                empty(204, &[])
            }
            "SetVaultAccessPolicy" => {
                let (name, mut v) = self.vault(r)?;
                let policy = body["Policy"]
                    .as_str()
                    .filter(|p| serde_json::from_str::<Value>(p).is_ok())
                    .ok_or_else(|| invalid("Policy must be a JSON policy"))?;
                v.policy = Some(policy.to_string());
                self.save(r, &name, &v)?;
                empty(204, &[])
            }
            "GetVaultAccessPolicy" => {
                let (_, v) = self.vault(r)?;
                let policy = v
                    .policy
                    .ok_or_else(|| missing("No access policy is set for the vault"))?;
                OpOutput::json(json!({ "Policy": policy }))
            }
            "DeleteVaultAccessPolicy" => {
                let (name, mut v) = self.vault(r)?;
                v.policy = None;
                self.save(r, &name, &v)?;
                empty(204, &[])
            }
            "AddTagsToVault" => {
                let (name, mut v) = self.vault(r)?;
                for (k, value) in body["Tags"].as_object().into_iter().flatten() {
                    v.tags
                        .insert(k.clone(), value.as_str().unwrap_or_default().to_string());
                }
                if v.tags.len() > 10 {
                    return Err(CloudError::invalid("a vault has at most 10 tags")
                        .with_code("LimitExceededException"));
                }
                self.save(r, &name, &v)?;
                empty(204, &[])
            }
            "RemoveTagsFromVault" => {
                let (name, mut v) = self.vault(r)?;
                for k in body["TagKeys"].as_array().into_iter().flatten() {
                    v.tags.remove(k.as_str().unwrap_or_default());
                }
                self.save(r, &name, &v)?;
                empty(204, &[])
            }
            "ListTagsForVault" => {
                let (_, v) = self.vault(r)?;
                let tags: Map<String, Value> =
                    v.tags.into_iter().map(|(k, v)| (k, json!(v))).collect();
                OpOutput::json(json!({ "Tags": tags }))
            }
            "InitiateMultipartUpload"
            | "UploadMultipartPart"
            | "CompleteMultipartUpload"
            | "AbortMultipartUpload"
            | "ListMultipartUploads"
            | "ListParts" => self.multipart(r, op)?,
            _ => return Err(CloudError::not_implemented(&r.ctx.service, &r.ctx.op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Glacier {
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
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        let req = Req {
            ctx,
            input: &input,
            account,
            region,
        };
        // `-` is the caller's own account.
        let named = req.param("accountId");
        if !named.is_empty() && named != "-" && named != req.account {
            return Err(missing("MCLE does not serve another account's vaults"));
        }
        if meta.name == "InitiateJob" {
            let (out, owed) = {
                let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
                self.initiate(&req)?
            };
            if let Some((topic, message)) = owed {
                self.notify(&req, &topic, &message).await;
            }
            return Ok(out);
        }
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        // Adding and removing tags differ only in the value of `operation`, which routes
        // cannot tell apart.
        let name = match (meta.name, req.input.query("operation")) {
            ("AddTagsToVault" | "RemoveTagsFromVault", Some("add")) => "AddTagsToVault",
            ("AddTagsToVault" | "RemoveTagsFromVault", Some("remove")) => "RemoveTagsFromVault",
            (other, _) => other,
        };
        self.run(&req, name)
    }
}
