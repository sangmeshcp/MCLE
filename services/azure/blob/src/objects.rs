use crate::kinds::{
    check_tags, header_tags, invalid_type, kind, protected, snapshot_bucket, tag_set, tags_value,
};
use crate::lease::{self, Lease};
use crate::{error, header, metadata, CONTENT, VERSION};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_engine_crud::CrudEngine;
use mcle_engine_object::{
    parse_range, Conditions, Entry, ListQuery, NewObject, ObjectEngine, ObjectError, Precondition,
    Version, Versioning, NULL_VERSION,
};
use mcle_sdk::{Body, CloudError, Host, OpInput, OpOutput, RequestContext, SandboxId};
use serde_json::{json, Map, Value};
use time::format_description::well_known::{Rfc2822, Rfc3339};
use time::OffsetDateTime;

const LEGACY: &str = "blob";
/// Record type the `storage` service keeps `blobServices/default` properties under.
const SERVICE_PROPERTIES: &str = "service_properties";
/// Options not acted on, so a request carrying one is refused.
const UNSUPPORTED: [&str; 7] = [
    "x-ms-if-tags",
    "x-ms-source-if-tags",
    "x-ms-encryption-key",
    "x-ms-encryption-scope",
    "x-ms-structured-body",
    "x-ms-seal-blob",
    "x-ms-source-encryption-key",
];

pub(crate) struct Container {
    pub account: String,
    pub name: String,
    pub key: String,
    pub versioning: Versioning,
}

pub(crate) struct Objects {
    pub(crate) engine: ObjectEngine,
    pub(crate) host: Host,
}

pub(crate) fn http_date(t: OffsetDateTime) -> String {
    t.format(&Rfc2822)
        .unwrap_or_default()
        .replace("+0000", "GMT")
}

pub(crate) fn parse_http_date(s: &str) -> Option<OffsetDateTime> {
    let s = s.trim().replace("GMT", "+0000");
    OffsetDateTime::parse(&s, &Rfc2822).ok()
}

pub(crate) fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub(crate) fn unesc(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn xml(status: u16, data: String) -> OpOutput {
    let mut out = OpOutput::empty(status);
    out.body = Body::Text {
        content_type: "application/xml".into(),
        data,
    };
    out.headers.push(("x-ms-version".into(), VERSION.into()));
    out
}

pub(crate) fn conditions(input: &OpInput) -> Conditions {
    Conditions {
        if_match: header(input, "if-match").map(str::to_string),
        if_none_match: header(input, "if-none-match").map(str::to_string),
        if_modified_since: header(input, "if-modified-since").and_then(parse_http_date),
        if_unmodified_since: header(input, "if-unmodified-since").and_then(parse_http_date),
    }
}

pub(crate) fn store(e: ObjectError) -> CloudError {
    CloudError::internal(format!("object store: {e:?}"))
}

pub(crate) fn not_found(method: &str) -> OpOutput {
    error(
        method,
        404,
        "BlobNotFound",
        "The specified blob does not exist.",
    )
}

pub(crate) fn fail(method: &str, e: ObjectError) -> Result<OpOutput, CloudError> {
    Ok(match e {
        ObjectError::NoSuchKey | ObjectError::DeleteMarker(_) | ObjectError::NoSuchVersion => {
            not_found(method)
        }
        ObjectError::Precondition(Precondition::NotModified) => {
            let mut o = OpOutput::empty(304);
            o.headers.push(("x-ms-version".into(), VERSION.into()));
            o
        }
        ObjectError::Precondition(Precondition::Failed) => error(
            method,
            412,
            "ConditionNotMet",
            "The condition specified using HTTP conditional header(s) is not met.",
        ),
        ObjectError::Store(m) => return Err(CloudError::internal(m)),
        _ => error(
            method,
            400,
            "InvalidBlockList",
            "The specified block list is invalid.",
        ),
    })
}

/// The `<Latest>`, `<Committed>` and `<Uncommitted>` entries of a Put Block List body, in order.
fn block_list(body: &str) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(i) = rest.find('<') {
        rest = &rest[i + 1..];
        let Some(kind) = ["Latest", "Committed", "Uncommitted"]
            .into_iter()
            .find(|k| rest.starts_with(&format!("{k}>")))
        else {
            continue;
        };
        rest = &rest[kind.len() + 1..];
        let close = format!("</{kind}>");
        let Some(end) = rest.find(&close) else { break };
        out.push((kind, unesc(rest[..end].trim())));
        rest = &rest[end + close.len()..];
    }
    out
}

/// Committed blocks of a version: `(id, offset, size)`. A blob uploaded in one request is one
/// unnamed block.
fn committed(v: &Version) -> Vec<(String, usize, usize)> {
    let mut off = 0;
    v.meta["blocks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| {
            let size = b[1].as_u64()? as usize;
            let r = (b[0].as_str()?.to_string(), off, size);
            off += size;
            Some(r)
        })
        .collect()
}

/// What an `x-ms-copy-source` URL on this emulator's blob endpoint names.
#[derive(Debug, PartialEq)]
pub(crate) struct Source {
    pub account: String,
    pub container: String,
    pub blob: String,
    pub version: Option<String>,
    pub snapshot: Option<String>,
}

pub(crate) fn copy_source(url: &str) -> Option<Source> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let (host, path) = rest.split_once('/')?;
    let (path, query) = match path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (path, None),
    };
    let (container, blob) = path.split_once('/')?;
    let param = |name: &str| {
        query.and_then(|q| {
            q.split('&')
                .find_map(|p| p.strip_prefix(name))
                .map(percent_decode)
        })
    };
    Some(Source {
        account: host.split('.').next()?.to_ascii_lowercase(),
        container: percent_decode(container).to_ascii_lowercase(),
        blob: percent_decode(blob),
        version: param("versionid="),
        snapshot: param("snapshot="),
    })
}

struct Include {
    metadata: bool,
    tags: bool,
}

fn blob_xml(name: &str, v: &Version, extra: &str, lease: Option<&Lease>, with: &Include) -> String {
    let m = &v.meta;
    let mut b = format!("<Blob><Name>{}</Name>{extra}<Properties>", esc(name));
    b.push_str(&format!(
        "<Creation-Time>{}</Creation-Time><Last-Modified>{}</Last-Modified><Etag>{}</Etag><Content-Length>{}</Content-Length>",
        esc(m["created"].as_str().unwrap_or_default()),
        http_date(v.modified),
        esc(v.etag.trim_matches('"')),
        v.data.len()
    ));
    for (n, tag) in [
        ("content-type", "Content-Type"),
        ("content-encoding", "Content-Encoding"),
        ("content-language", "Content-Language"),
        ("content-disposition", "Content-Disposition"),
        ("cache-control", "Cache-Control"),
    ] {
        match m["content"][n].as_str() {
            Some(val) => b.push_str(&format!("<{tag}>{}</{tag}>", esc(val))),
            None => b.push_str(&format!("<{tag} />")),
        }
    }
    if let Some(md5) = m["md5"].as_str().filter(|x| !x.is_empty()) {
        b.push_str(&format!("<Content-MD5>{}</Content-MD5>", esc(md5)));
    }
    b.push_str(&format!("<BlobType>{}</BlobType>", esc(kind(v))));
    match m["tier"].as_str() {
        Some(t) => b.push_str(&format!("<AccessTier>{}</AccessTier>", esc(t))),
        None => {
            b.push_str("<AccessTier>Hot</AccessTier><AccessTierInferred>true</AccessTierInferred>")
        }
    }
    if let Some(lease) = lease {
        let status = if lease.state.locked() {
            "locked"
        } else {
            "unlocked"
        };
        b.push_str(&format!(
            "<LeaseStatus>{status}</LeaseStatus><LeaseState>{}</LeaseState>",
            lease.state.name()
        ));
    }
    b.push_str("<ServerEncrypted>true</ServerEncrypted>");
    if let Some(n) = m["tags"].as_object().map(|t| t.len()).filter(|n| *n > 0) {
        b.push_str(&format!("<TagCount>{n}</TagCount>"));
    }
    if let Some(at) = m["deleted_at"].as_str() {
        b.push_str(&format!(
            "<DeletedTime>{}</DeletedTime><RemainingRetentionDays>{}</RemainingRetentionDays>",
            esc(at),
            m["retention_days"].as_i64().unwrap_or(0)
        ));
    }
    b.push_str("</Properties>");
    if with.metadata {
        b.push_str("<Metadata>");
        for (k, val) in m["metadata"].as_object().into_iter().flatten() {
            b.push_str(&format!(
                "<{k}>{}</{k}>",
                esc(val.as_str().unwrap_or_default())
            ));
        }
        b.push_str("</Metadata>");
    }
    if with.tags && m["tags"].is_object() {
        b.push_str(&format!("<Tags>{}</Tags>", tag_set(&m["tags"])));
    }
    b.push_str("</Blob>");
    b
}

impl Objects {
    pub fn new(host: &Host) -> Self {
        Objects {
            engine: ObjectEngine::new(host),
            host: host.clone(),
        }
    }

    pub fn bucket_key(account: &str, container: &str) -> String {
        mcle_cloud_azure::storage_props::blob_bucket(account, container)
    }

    /// The container's versioning, from the account's `blobServices/default` properties.
    pub fn versioning(crud: &CrudEngine, sb: &SandboxId, account: &str) -> Versioning {
        let suffix = format!(
            "/storageaccounts/{}/blobservices/default",
            account.to_ascii_lowercase()
        );
        let props = crud
            .list(sb, SERVICE_PROPERTIES, "")
            .into_iter()
            .find(|r| r.id.ends_with(&suffix));
        match props.as_ref().map(|r| &r.body["isVersioningEnabled"]) {
            Some(Value::Bool(true)) => Versioning::Enabled,
            Some(Value::Bool(false)) => Versioning::Suspended,
            _ => Versioning::Unversioned,
        }
    }

    /// Moves blobs kept as `blob` records before this engine existed into the container.
    pub fn adopt_legacy(
        &self,
        crud: &CrudEngine,
        sb: &SandboxId,
        c: &Container,
    ) -> Result<(), CloudError> {
        let prefix = format!(
            "blob:{}/{}/",
            c.account.to_ascii_lowercase(),
            c.name.to_ascii_lowercase()
        );
        for r in crud.list(sb, LEGACY, &prefix) {
            let b = &r.body;
            let mut meta = json!({
                "type": b["type"].as_str().unwrap_or("BlockBlob"),
                "md5": b["md5"],
                "content": b["content"],
                "metadata": b["metadata"],
                "created": b["created"],
            });
            if let Some(t) = b["tier"].as_str() {
                meta["tier"] = json!(t);
            }
            let data = B64
                .decode(b["data"].as_str().unwrap_or_default())
                .unwrap_or_default();
            meta["blocks"] = json!([["", data.len()]]);
            let modified = b["lastModified"]
                .as_str()
                .and_then(parse_http_date)
                .unwrap_or_else(|| self.host.clock.now());
            let entry = Entry {
                versions: vec![Version {
                    id: NULL_VERSION.into(),
                    delete_marker: false,
                    etag: b["etag"].as_str().unwrap_or_default().to_string(),
                    data,
                    modified,
                    parts: Vec::new(),
                    meta,
                }],
            };
            let name = b["name"].as_str().unwrap_or(&r.name);
            self.engine.adopt(sb, &c.key, name, &entry).map_err(store)?;
            crud.delete(sb, LEGACY, &r.id);
        }
        Ok(())
    }

    pub(crate) fn etag(&self) -> String {
        format!("\"0x{}\"", self.host.ids.hex(15).to_ascii_uppercase())
    }

    /// Azure names versions by their creation time, to 100 ns.
    fn version_id(&self, sb: &SandboxId, c: &Container, name: &str) -> Option<String> {
        if c.versioning != Versioning::Enabled {
            return None;
        }
        let now = self.host.clock.now();
        let taken: Vec<String> = self
            .engine
            .entry(sb, &c.key, name)
            .map(|e| e.versions.into_iter().map(|v| v.id).collect())
            .unwrap_or_default();
        let base = now
            .replace_nanosecond(0)
            .unwrap_or(now)
            .format(&Rfc3339)
            .unwrap_or_default()
            .trim_end_matches('Z')
            .to_string();
        let mut ticks = now.nanosecond() / 100;
        loop {
            let id = format!("{base}.{ticks:07}Z");
            if !taken.contains(&id) {
                return Some(id);
            }
            ticks += 1;
        }
    }

    pub(crate) fn content(input: &OpInput) -> Map<String, Value> {
        let mut content = Map::new();
        for n in CONTENT {
            if let Some(v) = header(input, &format!("x-ms-blob-{n}")) {
                content.insert(n.into(), json!(v));
            }
        }
        content
    }

    /// Facade fields for a new block blob written by `input`.
    pub(crate) fn new_meta(&self, input: &OpInput, data: &[u8], blocks: Value, md5: bool) -> Value {
        let mut content = Self::content(input);
        content
            .entry("content-type")
            .or_insert(json!("application/octet-stream"));
        let mut meta = json!({
            "type": "BlockBlob",
            "content": content,
            "metadata": metadata(input),
            "created": http_date(self.host.clock.now()),
            "blocks": blocks,
        });
        if md5 {
            meta["md5"] = json!(B64.encode(crate::md5(data)));
        } else if let Some(m) = header(input, "x-ms-blob-content-md5") {
            meta["md5"] = json!(m);
        }
        if let Some(t) = header(input, "x-ms-access-tier") {
            meta["tier"] = json!(t);
        }
        if let Some(t) = header(input, "x-ms-tags") {
            meta["tags"] = tags_value(&header_tags(t));
        }
        meta
    }

    pub(crate) fn write(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        data: Vec<u8>,
        mut meta: Value,
        cond: &Conditions,
    ) -> Result<Version, ObjectError> {
        if let Ok(prev) = self.engine.get(sb, &c.key, name, None) {
            meta["created"] = prev.meta["created"].clone();
        }
        let obj = NewObject {
            data,
            etag: self.etag(),
            meta,
            parts: Vec::new(),
            id: self.version_id(sb, c, name),
        };
        self.engine.put(sb, &c.key, name, obj, c.versioning, cond)
    }

    pub(crate) fn written(v: &Version, status: u16) -> OpOutput {
        let mut out = OpOutput::empty(status);
        out.headers = vec![
            ("etag".into(), v.etag.clone()),
            ("last-modified".into(), http_date(v.modified)),
            ("x-ms-request-server-encrypted".into(), "true".into()),
            ("x-ms-version".into(), VERSION.into()),
        ];
        if let Some(m) = v.meta["md5"].as_str() {
            out.headers.push(("content-md5".into(), m.into()));
        }
        if v.id != NULL_VERSION {
            out.headers.push(("x-ms-version-id".into(), v.id.clone()));
        }
        out
    }

    fn properties(v: &Version, current: bool) -> Vec<(String, String)> {
        let m = &v.meta;
        let mut h = vec![
            ("etag".into(), v.etag.clone()),
            ("last-modified".into(), http_date(v.modified)),
            (
                "x-ms-creation-time".into(),
                m["created"].as_str().unwrap_or_default().to_string(),
            ),
            (
                "x-ms-blob-type".into(),
                m["type"].as_str().unwrap_or("BlockBlob").to_string(),
            ),
            ("x-ms-server-encrypted".into(), "true".into()),
            ("x-ms-version".into(), VERSION.into()),
            ("accept-ranges".into(), "bytes".into()),
        ];
        match m["tier"].as_str() {
            Some(t) => h.push(("x-ms-access-tier".into(), t.into())),
            None => {
                h.push(("x-ms-access-tier".into(), "Hot".into()));
                h.push(("x-ms-access-tier-inferred".into(), "true".into()));
            }
        }
        for name in CONTENT {
            if let Some(val) = m["content"][name].as_str() {
                h.push((name.into(), val.into()));
            }
        }
        for (k, val) in m["metadata"].as_object().into_iter().flatten() {
            h.push((
                format!("x-ms-meta-{k}"),
                val.as_str().unwrap_or_default().into(),
            ));
        }
        if v.id != NULL_VERSION {
            h.push(("x-ms-version-id".into(), v.id.clone()));
            h.push(("x-ms-is-current-version".into(), current.to_string()));
        }
        match kind(v) {
            "PageBlob" => h.push((
                "x-ms-blob-sequence-number".into(),
                m["sequence"].as_u64().unwrap_or(0).to_string(),
            )),
            "AppendBlob" => {
                h.push((
                    "x-ms-blob-committed-block-count".into(),
                    m["appends"].as_u64().unwrap_or(0).to_string(),
                ));
                h.push(("x-ms-blob-sealed".into(), (m["sealed"] == true).to_string()));
            }
            _ => {}
        }
        if let Some(n) = m["tags"].as_object().map(|t| t.len()).filter(|n| *n > 0) {
            h.push(("x-ms-tag-count".into(), n.to_string()));
        }
        if m["legal_hold"].is_boolean() {
            h.push(("x-ms-legal-hold".into(), m["legal_hold"].to_string()));
        }
        for (k, h_name) in [
            ("immutable_until", "x-ms-immutability-policy-until-date"),
            ("immutability_mode", "x-ms-immutability-policy-mode"),
        ] {
            if let Some(val) = m[k].as_str() {
                h.push((h_name.into(), val.into()));
            }
        }
        if let Some(cp) = m["copy"].as_object() {
            for (k, h_name) in [
                ("id", "x-ms-copy-id"),
                ("source", "x-ms-copy-source"),
                ("status", "x-ms-copy-status"),
                ("progress", "x-ms-copy-progress"),
                ("completed", "x-ms-copy-completion-time"),
            ] {
                if let Some(val) = cp.get(k).and_then(Value::as_str) {
                    h.push((h_name.into(), val.into()));
                }
            }
        }
        h
    }

    /// The lease, option and immutability rules that apply before the operation runs.
    fn refused(
        &self,
        crud: &CrudEngine,
        sb: &SandboxId,
        op: &str,
        c: &Container,
        name: &str,
        input: &OpInput,
    ) -> Option<OpOutput> {
        let method = input.method.as_str();
        if let Some(h) = UNSUPPORTED.iter().find(|h| header(input, h).is_some()) {
            return Some(error(
                method,
                400,
                "UnsupportedHeader",
                &format!("MCLE does not support the {h} header."),
            ));
        }
        if header(input, "x-ms-tags").is_some_and(|t| !check_tags(&header_tags(t))) {
            return Some(error(
                method,
                400,
                "InvalidTags",
                "The tags specified are invalid.",
            ));
        }
        if name.is_empty() {
            return None;
        }
        let writes = matches!(
            op,
            "BlockBlob_Upload"
                | "BlockBlob_PutBlobFromUrl"
                | "BlockBlob_CommitBlockList"
                | "BlockBlob_StageBlock"
                | "BlockBlob_StageBlockFromURL"
                | "Blob_CopyFromURL"
                | "Blob_StartCopyFromURL"
                | "Blob_Delete"
                | "Blob_SetMetadata"
                | "Blob_SetHTTPHeaders"
                | "Blob_SetTags"
                | "PageBlob_Create"
                | "PageBlob_UploadPages"
                | "PageBlob_UploadPagesFromURL"
                | "PageBlob_ClearPages"
                | "PageBlob_Resize"
                | "PageBlob_UpdateSequenceNumber"
                | "PageBlob_CopyIncremental"
                | "AppendBlob_Create"
                | "AppendBlob_AppendBlock"
                | "AppendBlob_AppendBlockFromUrl"
                | "AppendBlob_Seal"
        );
        let lease = self.lease(crud, sb, c, name);
        if let Some(out) = lease::guard(&lease, input, writes, "Blob") {
            return Some(out);
        }
        // Deleting a snapshot leaves the base blob, and writing over an enabled version keeps it.
        if !writes || input.query("snapshot").is_some() || op == "Blob_SetTags" {
            return None;
        }
        let version = input.query("versionid").filter(|v| !v.is_empty());
        let kept = c.versioning == Versioning::Enabled && version.is_none();
        let held = self.engine.get(sb, &c.key, name, version).ok()?;
        (!kept && protected(&held, self.host.clock.now())).then(|| {
            error(
                method,
                409,
                "BlobImmutableDueToPolicy",
                "This operation is not permitted as the blob is immutable due to a policy.",
            )
        })
    }

    pub(crate) fn lease(
        &self,
        crud: &CrudEngine,
        sb: &SandboxId,
        c: &Container,
        name: &str,
    ) -> Lease {
        let key = lease::key(&c.key, Some(name));
        lease::read(crud, sb, &key, self.host.clock.now())
    }

    pub fn serve(
        &self,
        crud: &CrudEngine,
        ctx: &RequestContext,
        op: &str,
        c: &Container,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let method = input.method.as_str();
        let version = input.query("versionid").filter(|v| !v.is_empty());
        if let Some(out) = self.refused(crud, sb, op, c, name, input) {
            return Ok(out);
        }
        match op {
            "BlockBlob_Upload"
            | "BlockBlob_CommitBlockList"
            | "BlockBlob_StageBlock"
            | "BlockBlob_StageBlockFromURL"
            | "BlockBlob_PutBlobFromUrl"
                if self
                    .engine
                    .get(sb, &c.key, name, None)
                    .is_ok_and(|v| kind(&v) != "BlockBlob") =>
            {
                Ok(invalid_type(method))
            }
            "PageBlob_Create" => self.create(sb, c, name, input, true),
            "AppendBlob_Create" => self.create(sb, c, name, input, false),
            "AppendBlob_AppendBlock" | "AppendBlob_AppendBlockFromUrl" | "AppendBlob_Seal" => {
                self.append(sb, c, name, op, input)
            }
            "PageBlob_UploadPages"
            | "PageBlob_UploadPagesFromURL"
            | "PageBlob_ClearPages"
            | "PageBlob_Resize"
            | "PageBlob_UpdateSequenceNumber" => self.page_write(sb, c, name, op, input),
            "PageBlob_GetPageRanges" | "PageBlob_GetPageRangesDiff" => {
                self.page_ranges(sb, c, name, input)
            }
            "PageBlob_CopyIncremental" => self.copy_incremental(sb, c, name, input),
            "Blob_CreateSnapshot" => self.snapshot(sb, c, name, input),
            "Blob_GetTags" | "Blob_SetTags" => self.tags(sb, c, name, input),
            "Blob_SetLegalHold"
            | "Blob_SetImmutabilityPolicy"
            | "Blob_DeleteImmutabilityPolicy" => self.immutability(sb, c, name, op, input),
            "Blob_Undelete" => self.undelete(sb, c, name, input),
            "Blob_AcquireLease" | "Blob_ReleaseLease" | "Blob_RenewLease" | "Blob_ChangeLease"
            | "Blob_BreakLease" => {
                let v = match self.engine.get(sb, &c.key, name, None) {
                    Ok(v) => v,
                    Err(e) => return fail(method, e),
                };
                if let Err(p) = conditions(input).check(Some(&v), false) {
                    return fail(method, ObjectError::Precondition(p));
                }
                let mut out = lease::operate(
                    crud,
                    sb,
                    &lease::key(&c.key, Some(name)),
                    op.trim_start_matches("Blob_"),
                    input,
                    self.host.clock.now(),
                    self.host.ids.uuid().to_string(),
                )?;
                if (200..300).contains(&out.status) {
                    out.headers.push(("etag".into(), v.etag.clone()));
                    out.headers
                        .push(("last-modified".into(), http_date(v.modified)));
                }
                Ok(out)
            }
            "Blob_AbortCopyFromURL" => match self.engine.get(sb, &c.key, name, None) {
                // Copies finish inside the request that starts them.
                Ok(_) => Ok(error(
                    method,
                    409,
                    "NoPendingCopyOperation",
                    "There is currently no pending copy operation.",
                )),
                Err(e) => fail(method, e),
            },
            "Blob_GetAccountInfo" => Ok(crate::service::account_info(crud, ctx, &c.account, input)),
            "BlockBlob_StageBlockFromURL" => match self.source(sb, input) {
                Ok(data) => self.stage(sb, c, name, input, data),
                Err(out) => Ok(out),
            },
            "BlockBlob_Upload" => {
                let data = input.raw.to_vec();
                let blocks = json!([["", data.len()]]);
                let meta = self.new_meta(input, &data, blocks, true);
                match self.write(sb, c, name, data, meta, &conditions(input)) {
                    Ok(v) => Ok(Self::written(&v, 201)),
                    Err(e) => fail(method, e),
                }
            }
            "BlockBlob_PutBlobFromUrl" | "Blob_CopyFromURL" | "Blob_StartCopyFromURL" => {
                self.copy(ctx, op, c, name, input)
            }
            "BlockBlob_StageBlock" => self.stage(sb, c, name, input, input.raw.to_vec()),
            "BlockBlob_CommitBlockList" => self.commit(sb, c, name, input),
            "BlockBlob_GetBlockList" => self.block_list(sb, c, name, input),
            "Blob_GetProperties" | "Blob_Download" => {
                let snapshot = input.query("snapshot").filter(|s| !s.is_empty());
                let v = match self.read_version(sb, &c.key, name, version, snapshot) {
                    Ok(v) => v,
                    Err(e) => return fail(method, e),
                };
                if op == "Blob_Download" && v.meta["tier"] == "Archive" {
                    return Ok(error(
                        method,
                        409,
                        "BlobArchived",
                        "This operation is not permitted on an archived blob.",
                    ));
                }
                let current = snapshot.is_none()
                    && self
                        .engine
                        .entry(sb, &c.key, name)
                        .and_then(|e| e.latest().map(|l| l.id == v.id))
                        .unwrap_or(false);
                if let Err(p) = conditions(input).check(Some(&v), true) {
                    return fail(method, ObjectError::Precondition(p));
                }
                let mut out = OpOutput::empty(200);
                out.headers = Self::properties(&v, current);
                let lease = match snapshot {
                    Some(_) => lease::read(crud, sb, "", self.host.clock.now()),
                    None => self.lease(crud, sb, c, name),
                };
                out.headers
                    .push(("x-ms-lease-state".into(), lease.state.name().into()));
                out.headers.push((
                    "x-ms-lease-status".into(),
                    if lease.state.locked() {
                        "locked"
                    } else {
                        "unlocked"
                    }
                    .into(),
                ));
                if lease.state == lease::State::Leased {
                    out.headers.push((
                        "x-ms-lease-duration".into(),
                        if lease.duration < 0 {
                            "infinite"
                        } else {
                            "fixed"
                        }
                        .into(),
                    ));
                }
                let size = v.data.len() as u64;
                let range = header(input, "x-ms-range").or_else(|| header(input, "range"));
                let (start, end) = match parse_range(range, size) {
                    Ok(Some(r)) if op == "Blob_Download" => {
                        out.status = 206;
                        out.headers.push((
                            "content-range".into(),
                            format!("bytes {}-{}/{size}", r.0, r.1),
                        ));
                        out.headers.retain(|(k, _)| k != "content-md5");
                        if let Some(m) = v.meta["md5"].as_str() {
                            out.headers.push(("x-ms-blob-content-md5".into(), m.into()));
                        }
                        r
                    }
                    Err(_) if op == "Blob_Download" => {
                        let mut o = error(
                            method,
                            416,
                            "InvalidRange",
                            "The range specified is invalid for the current size of the resource.",
                        );
                        o.headers
                            .push(("content-range".into(), format!("bytes */{size}")));
                        return Ok(o);
                    }
                    _ => (0, size.saturating_sub(1)),
                };
                if let Some(m) = v.meta["md5"].as_str() {
                    if out.status == 200 {
                        out.headers.push(("content-md5".into(), m.into()));
                    }
                }
                let data = if size == 0 {
                    Vec::new()
                } else {
                    v.data[start as usize..=end as usize].to_vec()
                };
                out.headers
                    .push(("content-length".into(), data.len().to_string()));
                if op == "Blob_Download" {
                    out.body = Body::Bytes {
                        content_type: v.meta["content"]["content-type"]
                            .as_str()
                            .unwrap_or("application/octet-stream")
                            .into(),
                        data: data.into(),
                    };
                }
                Ok(out)
            }
            "Blob_Delete" => self.remove(crud, sb, c, name, input),
            "Blob_SetMetadata" | "Blob_SetHTTPHeaders" | "Blob_SetTier" => {
                self.update(sb, op, c, name, version, input)
            }
            "Container_ListBlobFlatSegment" | "Container_ListBlobHierarchySegment" => {
                Ok(self.list(crud, sb, c, input))
            }
            _ => Err(CloudError::not_implemented("blob", op)),
        }
    }

    fn remove(
        &self,
        crud: &CrudEngine,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let version = input.query("versionid").filter(|v| !v.is_empty());
        let snapshot = input.query("snapshot").filter(|s| !s.is_empty());
        let current = match self.read_version(sb, &c.key, name, version, snapshot) {
            Ok(v) => v,
            Err(e) => return fail(method, e),
        };
        if let Err(p) = conditions(input).check(Some(&current), false) {
            return fail(method, ObjectError::Precondition(p));
        }
        // Versioning already keeps what a delete removes.
        let days = Self::soft_delete_days(crud, sb, &c.account)
            .filter(|_| c.versioning == Versioning::Unversioned);
        let done = |permanent: bool| {
            let mut out = OpOutput::empty(202);
            out.headers
                .push(("x-ms-delete-type-permanent".into(), permanent.to_string()));
            out.headers.push(("x-ms-version".into(), VERSION.into()));
            Ok(out)
        };
        let drop_snapshot = |id: &str, v: &Version| -> Result<(), ObjectError> {
            if let Some(d) = days {
                self.retain(sb, c, name, v, Some(id), d)?;
            }
            self.engine
                .delete(sb, &snapshot_bucket(c), name, Some(id), Versioning::Enabled)?;
            Ok(())
        };
        if let Some(s) = snapshot {
            drop_snapshot(s, &current).map_err(store)?;
            return done(days.is_none());
        }
        let snapshots = if version.is_none() {
            self.snapshots(sb, c, name)
        } else {
            Vec::new()
        };
        match header(input, "x-ms-delete-snapshots") {
            None if !snapshots.is_empty() => {
                return Ok(error(
                    method,
                    409,
                    "SnapshotsPresent",
                    "This operation is not permitted while the blob has snapshots.",
                ))
            }
            None => {}
            Some("include" | "only") => {
                for v in &snapshots {
                    drop_snapshot(&v.id, v).map_err(store)?;
                }
                if header(input, "x-ms-delete-snapshots") == Some("only") {
                    return done(days.is_none());
                }
            }
            Some(_) => {
                return Ok(error(
                    method,
                    400,
                    "InvalidHeaderValue",
                    "x-ms-delete-snapshots must be include or only.",
                ))
            }
        }
        if let Some(d) = days {
            self.retain(sb, c, name, &current, None, d).map_err(store)?;
        }
        // Deleting the base blob of a versioned container keeps it as a previous version.
        match self.engine.delete(sb, &c.key, name, version, c.versioning) {
            Ok(_) => {
                lease::remove(crud, sb, &lease::key(&c.key, Some(name)));
                done(days.is_none())
            }
            Err(e) => fail(method, e),
        }
    }

    fn update(
        &self,
        sb: &SandboxId,
        op: &str,
        c: &Container,
        name: &str,
        version: Option<&str>,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let current = match self.engine.get(sb, &c.key, name, version) {
            Ok(v) => v,
            Err(e) => return fail(method, e),
        };
        if let Err(p) = conditions(input).check(Some(&current), false) {
            return fail(method, ObjectError::Precondition(p));
        }
        if op == "Blob_SetTier" {
            let tier = header(input, "x-ms-access-tier").unwrap_or("Hot");
            if !matches!(tier, "Hot" | "Cool" | "Cold" | "Archive") {
                return Ok(error(
                    method,
                    400,
                    "InvalidHeaderValue",
                    "The value for one of the HTTP headers is not in the correct format.",
                ));
            }
            let set = |m: &mut Value| m["tier"] = json!(tier);
            if let Err(e) = self.engine.update_meta(sb, &c.key, name, version, set) {
                return fail(method, e);
            }
            let mut out = OpOutput::empty(200);
            out.headers.push(("x-ms-version".into(), VERSION.into()));
            return Ok(out);
        }
        let mut meta = current.meta.clone();
        if op == "Blob_SetMetadata" {
            meta["metadata"] = Value::Object(metadata(input));
        } else {
            meta["content"] = Value::Object(Self::content(input));
            match header(input, "x-ms-blob-content-md5") {
                Some(m) => meta["md5"] = json!(m),
                None => {
                    if let Some(o) = meta.as_object_mut() {
                        o.remove("md5");
                    }
                }
            }
        }
        // Set Metadata on a versioned blob makes a new version; the other updates do not.
        let v = if op == "Blob_SetMetadata" || c.versioning != Versioning::Enabled {
            self.write(sb, c, name, current.data, meta, &Conditions::default())
        } else {
            self.engine
                .update_meta(sb, &c.key, name, version, |m| *m = meta)
        };
        match v {
            Ok(v) => {
                let mut out = OpOutput::empty(200);
                out.headers = vec![
                    ("etag".into(), v.etag.clone()),
                    ("last-modified".into(), http_date(v.modified)),
                    ("x-ms-version".into(), VERSION.into()),
                ];
                if v.id != NULL_VERSION && op == "Blob_SetMetadata" {
                    out.headers.push(("x-ms-version-id".into(), v.id));
                }
                Ok(out)
            }
            Err(e) => fail(method, e),
        }
    }

    fn copy(
        &self,
        ctx: &RequestContext,
        op: &str,
        c: &Container,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let method = input.method.as_str();
        let url = header(input, "x-ms-copy-source").unwrap_or_default();
        let missing = || {
            if op == "Blob_StartCopyFromURL" {
                not_found(method)
            } else {
                error(
                    method,
                    404,
                    "CannotVerifyCopySource",
                    "The specified blob does not exist.",
                )
            }
        };
        let Some(from) = copy_source(url) else {
            return Ok(missing());
        };
        let src_key = Self::bucket_key(&from.account, &from.container);
        let Ok(src) = self.read_version(
            sb,
            &src_key,
            &from.blob,
            from.version.as_deref(),
            from.snapshot.as_deref(),
        ) else {
            return Ok(missing());
        };
        if src.meta["tier"] == "Archive" {
            return Ok(error(
                method,
                409,
                "BlobArchived",
                "This operation is not permitted on an archived blob.",
            ));
        }
        let mut meta = if op == "BlockBlob_PutBlobFromUrl" {
            let mut m = self.new_meta(input, &src.data, json!([["", src.data.len()]]), true);
            if header(input, "x-ms-copy-source-blob-properties") != Some("false")
                && Self::content(input).is_empty()
            {
                m["content"] = src.meta["content"].clone();
            }
            m
        } else {
            let mut m = src.meta.clone();
            let meta = metadata(input);
            if !meta.is_empty() {
                m["metadata"] = Value::Object(meta);
            }
            if let Some(t) = header(input, "x-ms-access-tier") {
                m["tier"] = json!(t);
            }
            m["created"] = json!(http_date(self.host.clock.now()));
            m
        };
        let copy_id = self.host.ids.uuid().to_string();
        if op != "BlockBlob_PutBlobFromUrl" {
            let size = src.data.len();
            meta["copy"] = json!({
                "id": copy_id,
                "source": url,
                "status": "success",
                "progress": format!("{size}/{size}"),
                "completed": http_date(self.host.clock.now()),
            });
        }
        let v = match self.write(sb, c, name, src.data, meta, &conditions(input)) {
            Ok(v) => v,
            Err(e) => return fail(method, e),
        };
        let status = if op == "BlockBlob_PutBlobFromUrl" {
            201
        } else {
            202
        };
        let mut out = Self::written(&v, status);
        if op != "BlockBlob_PutBlobFromUrl" {
            out.headers.push(("x-ms-copy-id".into(), copy_id));
            out.headers
                .push(("x-ms-copy-status".into(), "success".into()));
        }
        Ok(out)
    }

    /// The upload holding `name`'s uncommitted blocks; each part's etag is its block id.
    pub(crate) fn pending(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
    ) -> Option<mcle_engine_object::Upload> {
        self.engine
            .uploads(sb, &c.key)
            .into_iter()
            .find(|u| u.key == name)
    }

    fn stage(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        input: &OpInput,
        data: Vec<u8>,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let Some(id) = input.query("blockid").filter(|b| !b.is_empty()) else {
            return Ok(error(
                method,
                400,
                "InvalidQueryParameterValue",
                "Value for one of the query parameters specified in the request URI is invalid.",
            ));
        };
        let up = match self.pending(sb, c, name) {
            Some(u) => u,
            None => self
                .engine
                .create_upload(sb, &c.key, name, Value::Null)
                .map_err(store)?,
        };
        let number = up
            .parts
            .values()
            .find(|p| p.etag == id)
            .map(|p| p.number)
            .unwrap_or_else(|| {
                let mut n = u32::from_str_radix(&self.host.ids.hex(8), 16).unwrap_or(1) | 1;
                while up.parts.contains_key(&n) {
                    n = n.wrapping_add(2);
                }
                n
            });
        let md5 = B64.encode(crate::md5(&data));
        self.engine
            .put_part(sb, &c.key, &up.id, number, data, id.to_string())
            .map_err(store)?;
        let mut out = OpOutput::empty(201);
        out.headers = vec![
            ("content-md5".into(), md5),
            ("x-ms-request-server-encrypted".into(), "true".into()),
            ("x-ms-version".into(), VERSION.into()),
        ];
        Ok(out)
    }

    fn commit(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let body = String::from_utf8_lossy(&input.raw).into_owned();
        let up = self.pending(sb, c, name);
        let current = self.engine.get(sb, &c.key, name, None).ok();
        let held: Vec<(String, usize, usize)> = current.as_ref().map(committed).unwrap_or_default();
        let mut data = Vec::new();
        let mut blocks = Vec::new();
        for (kind, id) in block_list(&body) {
            let staged = || {
                up.as_ref()
                    .and_then(|u| u.parts.values().find(|p| p.etag == id))
                    .map(|p| p.data.as_slice())
            };
            let kept = || {
                let cur = current.as_ref()?;
                held.iter()
                    .find(|(b, _, _)| *b == id)
                    .map(|(_, off, size)| &cur.data[*off..off + size])
            };
            let bytes = match kind {
                "Uncommitted" => staged(),
                "Committed" => kept(),
                _ => staged().or_else(kept),
            };
            let Some(bytes) = bytes else {
                return Ok(error(
                    method,
                    400,
                    "InvalidBlockList",
                    "The specified block list is invalid.",
                ));
            };
            blocks.push(json!([id, bytes.len()]));
            data.extend_from_slice(bytes);
        }
        let meta = self.new_meta(input, &data, Value::Array(blocks), false);
        let v = match self.write(sb, c, name, data, meta, &conditions(input)) {
            Ok(v) => v,
            Err(e) => return fail(method, e),
        };
        if let Some(u) = up {
            let _ = self.engine.abort_upload(sb, &c.key, &u.id);
        }
        let mut out = Self::written(&v, 201);
        out.headers.retain(|(k, _)| k != "content-md5");
        Ok(out)
    }

    fn block_list(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let which = input
            .query("blocklisttype")
            .unwrap_or("committed")
            .to_ascii_lowercase();
        let current = self.engine.get(sb, &c.key, name, None).ok();
        let up = self.pending(sb, c, name);
        if current.is_none() && up.is_none() {
            return Ok(not_found(&input.method));
        }
        let block = |id: &str, size: usize| {
            format!("<Block><Name>{}</Name><Size>{size}</Size></Block>", esc(id))
        };
        let mut s = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><BlockList>");
        if which != "uncommitted" {
            s.push_str("<CommittedBlocks>");
            for (id, _, size) in current.as_ref().map(committed).unwrap_or_default() {
                if !id.is_empty() {
                    s.push_str(&block(&id, size));
                }
            }
            s.push_str("</CommittedBlocks>");
        }
        if which != "committed" {
            s.push_str("<UncommittedBlocks>");
            let mut parts: Vec<_> = up.iter().flat_map(|u| u.parts.values()).collect();
            parts.sort_by_key(|p| p.modified);
            for p in parts {
                s.push_str(&block(&p.etag, p.data.len()));
            }
            s.push_str("</UncommittedBlocks>");
        }
        s.push_str("</BlockList>");
        let mut out = xml(200, s);
        if let Some(v) = &current {
            out.headers.push(("etag".into(), v.etag.clone()));
            out.headers
                .push(("last-modified".into(), http_date(v.modified)));
            out.headers
                .push(("x-ms-blob-content-length".into(), v.data.len().to_string()));
        }
        Ok(out)
    }

    fn list(&self, crud: &CrudEngine, sb: &SandboxId, c: &Container, input: &OpInput) -> OpOutput {
        let prefix = input.query("prefix").unwrap_or_default();
        let delimiter = input.query("delimiter").filter(|d| !d.is_empty());
        let marker = input.query("marker").filter(|m| !m.is_empty());
        let max = input
            .query("maxresults")
            .and_then(|m| m.parse().ok())
            .unwrap_or(5000usize);
        let include: Vec<&str> = input
            .query("include")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .collect();
        let versions = include.iter().any(|i| i.eq_ignore_ascii_case("versions"));
        let with_meta = include.iter().any(|i| i.eq_ignore_ascii_case("metadata"));
        let decoded = marker
            .and_then(|m| B64.decode(m).ok())
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        let (after, after_version) = match decoded.as_deref().map(|d| d.split_once('\n')) {
            Some(Some((k, v))) => (Some(k), Some(v)),
            Some(None) => (decoded.as_deref(), None),
            None => (None, None),
        };
        let q = ListQuery {
            prefix,
            delimiter,
            after,
            after_version: after_version.filter(|_| versions),
            max: max.max(1),
        };
        let listing = if versions {
            self.engine.list_versions(sb, &c.key, &q)
        } else {
            self.engine.list(sb, &c.key, &q)
        };
        let mut s = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><EnumerationResults ServiceEndpoint=\"https://{}.blob.core.windows.net/\" ContainerName=\"{}\">",
            esc(&c.account),
            esc(&c.name)
        );
        if !prefix.is_empty() {
            s.push_str(&format!("<Prefix>{}</Prefix>", esc(prefix)));
        }
        if let Some(m) = marker {
            s.push_str(&format!("<Marker>{}</Marker>", esc(m)));
        }
        if input.query("maxresults").is_some() {
            s.push_str(&format!("<MaxResults>{max}</MaxResults>"));
        }
        if let Some(d) = delimiter {
            s.push_str(&format!("<Delimiter>{}</Delimiter>", esc(d)));
        }
        s.push_str("<Blobs>");
        let has = |what: &str| include.iter().any(|i| i.eq_ignore_ascii_case(what));
        let with = Include {
            metadata: with_meta,
            tags: has("tags"),
        };
        let mut items: Vec<(String, String)> = Vec::new();
        for it in &listing.items {
            if it.version.delete_marker {
                continue;
            }
            if has("snapshots") {
                for snap in self.snapshots(sb, c, &it.key) {
                    let extra = format!("<Snapshot>{}</Snapshot>", esc(&snap.id));
                    items.push((
                        it.key.clone(),
                        blob_xml(&it.key, &snap, &extra, None, &with),
                    ));
                }
            }
            let v = &it.version;
            let mut extra = String::new();
            if v.id != NULL_VERSION {
                extra.push_str(&format!("<VersionId>{}</VersionId>", esc(&v.id)));
                if it.latest {
                    extra.push_str("<IsCurrentVersion>true</IsCurrentVersion>");
                }
            }
            let lease = self.lease(crud, sb, c, &it.key);
            items.push((
                it.key.clone(),
                blob_xml(&it.key, v, &extra, Some(&lease), &with),
            ));
        }
        if has("deleted") {
            let upper = listing.next.as_deref().filter(|_| listing.truncated);
            for (key, v) in self.deleted(sb, c) {
                let in_page = key.starts_with(prefix)
                    && after.is_none_or(|a| key.as_str() > a)
                    && upper.is_none_or(|u| key.as_str() <= u);
                let snapshot = v.meta["snapshot"].as_str();
                if !in_page || (snapshot.is_some() && !has("snapshots")) {
                    continue;
                }
                let mut extra = String::from("<Deleted>true</Deleted>");
                if let Some(s) = snapshot {
                    extra.push_str(&format!("<Snapshot>{}</Snapshot>", esc(s)));
                }
                items.push((key.clone(), blob_xml(&key, &v, &extra, None, &with)));
            }
        }
        for p in &listing.prefixes {
            items.push((
                p.clone(),
                format!("<BlobPrefix><Name>{}</Name></BlobPrefix>", esc(p)),
            ));
        }
        items.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, b) in items {
            s.push_str(&b);
        }
        s.push_str("</Blobs>");
        match (&listing.next, listing.truncated) {
            (Some(next), true) => {
                let raw = match listing.next_version.as_deref().filter(|_| versions) {
                    Some(v) => format!("{next}\n{v}"),
                    None => next.clone(),
                };
                s.push_str(&format!("<NextMarker>{}</NextMarker>", B64.encode(raw)));
            }
            _ => s.push_str("<NextMarker />"),
        }
        s.push_str("</EnumerationResults>");
        xml(200, s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_lists_parse_in_order() {
        let b = "<?xml version=\"1.0\"?><BlockList><Latest>QQ==</Latest><Committed>Qg==</Committed><Uncommitted>Qw==</Uncommitted></BlockList>";
        assert_eq!(
            block_list(b),
            vec![
                ("Latest", "QQ==".to_string()),
                ("Committed", "Qg==".to_string()),
                ("Uncommitted", "Qw==".to_string())
            ]
        );
    }

    #[test]
    fn copy_sources_name_account_container_and_blob() {
        assert_eq!(
            copy_source("http://Acct1.blob.core.windows.net/data/dir/a%20b.txt?versionid=v1&sig=x"),
            Some(Source {
                account: "acct1".into(),
                container: "data".into(),
                blob: "dir/a b.txt".into(),
                version: Some("v1".into()),
                snapshot: None,
            })
        );
    }
}
