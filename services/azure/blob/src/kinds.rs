//! Append and page blobs, snapshots, tags, soft delete and immutability.

use crate::objects::{
    conditions, copy_source, esc, fail, http_date, not_found, parse_http_date, store, xml,
    Container, Objects,
};
use crate::{error, header, VERSION};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_engine_crud::CrudEngine;
use mcle_engine_object::{
    Conditions, ListQuery, NewObject, ObjectError, Version, Versioning, NULL_VERSION,
};
use mcle_sdk::{CloudError, OpInput, OpOutput, SandboxId};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::Duration;

/// Page blobs are held in memory, so their size is capped.
const MAX_PAGE_BLOB: usize = 256 << 20;
const PAGE: usize = 512;
const MAX_BLOCK: usize = 100 << 20;
const MAX_PAGE_WRITE: usize = 4 << 20;

pub(crate) fn snapshot_bucket(c: &Container) -> String {
    format!("{}\u{2}snapshots", c.key)
}

pub(crate) fn deleted_bucket(c: &Container) -> String {
    format!("{}\u{2}deleted", c.key)
}

pub(crate) fn kind(v: &Version) -> &str {
    v.meta["type"].as_str().unwrap_or("BlockBlob")
}

pub(crate) fn invalid_type(method: &str) -> OpOutput {
    error(
        method,
        409,
        "InvalidBlobType",
        "The blob type is invalid for this operation.",
    )
}

fn invalid_header(method: &str, message: &str) -> OpOutput {
    error(method, 400, "InvalidHeaderValue", message)
}

fn ok(status: u16) -> OpOutput {
    let mut out = OpOutput::empty(status);
    out.headers.push(("x-ms-version".into(), VERSION.into()));
    out
}

fn stamped(v: &Version, status: u16) -> OpOutput {
    let mut out = ok(status);
    out.headers.push(("etag".into(), v.etag.clone()));
    out.headers
        .push(("last-modified".into(), http_date(v.modified)));
    out.headers
        .push(("x-ms-request-server-encrypted".into(), "true".into()));
    out
}

/// Whether a legal hold or an unexpired immutability policy protects the version.
pub(crate) fn protected(v: &Version, now: time::OffsetDateTime) -> bool {
    v.meta["legal_hold"] == true
        || v.meta["immutable_until"]
            .as_str()
            .and_then(parse_http_date)
            .is_some_and(|t| t > now)
}

fn valid_tag(s: &str, max: usize) -> bool {
    s.len() <= max
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || " +-./:=_".contains(c))
}

/// Up to ten tags, with the characters Azure allows.
pub(crate) fn check_tags(tags: &[(String, String)]) -> bool {
    tags.len() <= 10
        && tags
            .iter()
            .all(|(k, v)| !k.is_empty() && valid_tag(k, 128) && valid_tag(v, 256))
}

/// The `x-ms-tags` header: a URL-encoded query string.
pub(crate) fn header_tags(value: &str) -> Vec<(String, String)> {
    mcle_sdk::util::parse_query(value)
}

pub(crate) fn tags_value(tags: &[(String, String)]) -> Value {
    Value::Object(tags.iter().map(|(k, v)| (k.clone(), json!(v))).collect())
}

pub(crate) fn tag_set(tags: &Value) -> String {
    let mut s = String::from("<TagSet>");
    for (k, v) in tags.as_object().into_iter().flatten() {
        s.push_str(&format!(
            "<Tag><Key>{}</Key><Value>{}</Value></Tag>",
            esc(k),
            esc(v.as_str().unwrap_or_default())
        ));
    }
    s.push_str("</TagSet>");
    s
}

/// Text of every `<name>…</name>` element, in order.
pub(crate) fn elements<'a>(body: &'a str, name: &str) -> Vec<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(i) = rest.find(&open) {
        rest = &rest[i + open.len()..];
        let Some(end) = rest.find(&close) else { break };
        out.push(&rest[..end]);
        rest = &rest[end + close.len()..];
    }
    out
}

/// `bytes=a-b` as `[a, b + 1)`.
fn byte_range(value: &str) -> Option<(usize, usize)> {
    let (a, b) = value.strip_prefix("bytes=")?.split_once('-')?;
    let a: usize = a.trim().parse().ok()?;
    let b: usize = b.trim().parse().ok()?;
    (b >= a).then(|| (a, b + 1))
}

/// Written page ranges, sorted and disjoint.
pub(crate) fn pages(v: &Version) -> Vec<(usize, usize)> {
    v.meta["pages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| Some((r[0].as_u64()? as usize, r[1].as_u64()? as usize)))
        .collect()
}

fn set_range(ranges: &[(usize, usize)], a: usize, b: usize, written: bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for &(s, e) in ranges {
        if s < a {
            out.push((s, e.min(a)));
        }
        if e > b {
            out.push((s.max(b), e));
        }
    }
    if written {
        out.push((a, b));
    }
    out.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in out {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    merged
}

fn pages_value(ranges: &[(usize, usize)]) -> Value {
    Value::Array(ranges.iter().map(|(a, b)| json!([a, b])).collect())
}

fn sequence(v: &Version) -> u64 {
    v.meta["sequence"].as_u64().unwrap_or(0)
}

impl Objects {
    /// Stores new content or facade fields for the current version without making a new one.
    fn rewrite(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        current: &Version,
        data: Vec<u8>,
        meta: Value,
    ) -> Result<Version, ObjectError> {
        if c.versioning == Versioning::Enabled {
            self.engine
                .delete(sb, &c.key, name, Some(&current.id), c.versioning)?;
        }
        let obj = NewObject {
            data,
            etag: self.etag(),
            meta,
            parts: Vec::new(),
            id: Some(current.id.clone()),
        };
        self.engine
            .put(sb, &c.key, name, obj, c.versioning, &Conditions::default())
    }

    /// Bytes a `*FromUrl` operation reads: a blob of this emulator, optionally a range of it.
    pub(crate) fn source(&self, sb: &SandboxId, input: &OpInput) -> Result<Vec<u8>, OpOutput> {
        let method = input.method.as_str();
        let url = header(input, "x-ms-copy-source").unwrap_or_default();
        let found = copy_source(url).and_then(|s| {
            let key = Self::bucket_key(&s.account, &s.container);
            self.read_version(
                sb,
                &key,
                &s.blob,
                s.version.as_deref(),
                s.snapshot.as_deref(),
            )
            .ok()
        });
        let Some(v) = found else {
            return Err(error(
                method,
                404,
                "CannotVerifyCopySource",
                "The specified blob does not exist.",
            ));
        };
        let Some(range) = header(input, "x-ms-source-range") else {
            return Ok(v.data);
        };
        match byte_range(range) {
            Some((a, b)) if b <= v.data.len() => Ok(v.data[a..b].to_vec()),
            _ => Err(error(
                method,
                416,
                "InvalidRange",
                "The range specified is invalid for the current size of the resource.",
            )),
        }
    }

    /// The version or snapshot of a blob in `bucket`.
    pub(crate) fn read_version(
        &self,
        sb: &SandboxId,
        bucket: &str,
        name: &str,
        version: Option<&str>,
        snapshot: Option<&str>,
    ) -> Result<Version, ObjectError> {
        match snapshot {
            Some(s) => self
                .engine
                .get(sb, &format!("{bucket}\u{2}snapshots"), name, Some(s)),
            None => self.engine.get(sb, bucket, name, version),
        }
    }

    pub(crate) fn snapshots(&self, sb: &SandboxId, c: &Container, name: &str) -> Vec<Version> {
        self.engine
            .entry(sb, &snapshot_bucket(c), name)
            .map(|e| e.versions)
            .unwrap_or_default()
    }

    /// Creates an empty page or append blob.
    pub(crate) fn create(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        input: &OpInput,
        page: bool,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let mut size = 0;
        if page {
            let length = header(input, "x-ms-blob-content-length").and_then(|v| v.parse().ok());
            size = match length {
                Some(n) if n % PAGE == 0 && n <= MAX_PAGE_BLOB => n,
                Some(n) if n % PAGE == 0 => {
                    return Ok(invalid_header(
                        method,
                        "MCLE holds page blobs of up to 256 MiB.",
                    ))
                }
                _ => {
                    return Ok(invalid_header(
                        method,
                        "x-ms-blob-content-length must be a multiple of 512.",
                    ))
                }
            };
        }
        if let Ok(prev) = self.engine.get(sb, &c.key, name, None) {
            if kind(&prev) != if page { "PageBlob" } else { "AppendBlob" } {
                return Ok(invalid_type(method));
            }
        }
        let data = vec![0; size];
        let mut meta = self.new_meta(input, &data, json!([]), false);
        meta["type"] = json!(if page { "PageBlob" } else { "AppendBlob" });
        if page {
            meta["pages"] = json!([]);
            meta["sequence"] = json!(header(input, "x-ms-blob-sequence-number")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0));
        } else {
            meta["appends"] = json!(0);
        }
        match self.write(sb, c, name, data, meta, &conditions(input)) {
            Ok(v) => {
                let mut out = Self::written(&v, 201);
                out.headers.retain(|(k, _)| k != "content-md5");
                Ok(out)
            }
            Err(e) => fail(method, e),
        }
    }

    /// `AppendBlock`, `AppendBlockFromUrl` and `Seal`.
    pub(crate) fn append(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let current = match self.engine.get(sb, &c.key, name, None) {
            Ok(v) => v,
            Err(e) => return fail(method, e),
        };
        if kind(&current) != "AppendBlob" {
            return Ok(invalid_type(method));
        }
        if let Err(p) = conditions(input).check(Some(&current), false) {
            return fail(method, ObjectError::Precondition(p));
        }
        let number = |h: &str| header(input, h).and_then(|v| v.parse::<usize>().ok());
        if number("x-ms-blob-condition-appendpos").is_some_and(|p| p != current.data.len()) {
            return Ok(error(
                method,
                412,
                "AppendPositionConditionNotMet",
                "The append position condition specified was not met.",
            ));
        }
        let mut meta = current.meta.clone();
        if op == "AppendBlob_Seal" {
            meta["sealed"] = json!(true);
            let v = self
                .rewrite(sb, c, name, &current, current.data.clone(), meta)
                .map_err(store)?;
            let mut out = stamped(&v, 200);
            out.headers.push(("x-ms-blob-sealed".into(), "true".into()));
            return Ok(out);
        }
        if current.meta["sealed"] == true {
            return Ok(error(
                method,
                409,
                "BlobIsSealed",
                "The blob is sealed and cannot be written.",
            ));
        }
        let block = if op == "AppendBlob_AppendBlockFromUrl" {
            match self.source(sb, input) {
                Ok(b) => b,
                Err(out) => return Ok(out),
            }
        } else {
            input.raw.to_vec()
        };
        if block.is_empty() || block.len() > MAX_BLOCK {
            return Ok(invalid_header(method, "The block size is invalid."));
        }
        let appends = current.meta["appends"].as_u64().unwrap_or(0) + 1;
        if appends > 50_000 {
            return Ok(error(
                method,
                409,
                "BlockCountExceedsLimit",
                "The committed block count cannot exceed 50,000 blocks.",
            ));
        }
        let offset = current.data.len();
        if number("x-ms-blob-condition-maxsize").is_some_and(|m| offset + block.len() > m) {
            return Ok(error(
                method,
                412,
                "MaxBlobSizeConditionNotMet",
                "The max blob size condition specified was not met.",
            ));
        }
        let md5 = B64.encode(crate::md5(&block));
        let mut data = current.data.clone();
        data.extend_from_slice(&block);
        meta["appends"] = json!(appends);
        if let Some(o) = meta.as_object_mut() {
            o.remove("md5");
        }
        let v = self
            .rewrite(sb, c, name, &current, data, meta)
            .map_err(store)?;
        let mut out = stamped(&v, 201);
        out.headers.push(("content-md5".into(), md5));
        out.headers
            .push(("x-ms-blob-append-offset".into(), offset.to_string()));
        out.headers.push((
            "x-ms-blob-committed-block-count".into(),
            appends.to_string(),
        ));
        Ok(out)
    }

    /// Writes, clears, resizes and renumbers page blobs.
    pub(crate) fn page_write(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let current = match self.engine.get(sb, &c.key, name, None) {
            Ok(v) => v,
            Err(e) => return fail(method, e),
        };
        if kind(&current) != "PageBlob" {
            return Ok(invalid_type(method));
        }
        if let Err(p) = conditions(input).check(Some(&current), false) {
            return fail(method, ObjectError::Precondition(p));
        }
        let number = |h: &str| header(input, h).and_then(|v| v.parse::<u64>().ok());
        let seq = sequence(&current);
        let unmet = number("x-ms-if-sequence-number-le").is_some_and(|n| seq > n)
            || number("x-ms-if-sequence-number-lt").is_some_and(|n| seq >= n)
            || number("x-ms-if-sequence-number-eq").is_some_and(|n| seq != n);
        if unmet {
            return Ok(error(
                method,
                412,
                "SequenceNumberConditionNotMet",
                "The sequence number condition specified was not met.",
            ));
        }
        let mut meta = current.meta.clone();
        let mut data = current.data.clone();
        match op {
            "PageBlob_Resize" => {
                let Some(size) = number("x-ms-blob-content-length")
                    .map(|n| n as usize)
                    .filter(|n| n % PAGE == 0 && *n <= MAX_PAGE_BLOB)
                else {
                    return Ok(invalid_header(
                        method,
                        "x-ms-blob-content-length must be a multiple of 512, up to 256 MiB here.",
                    ));
                };
                let kept = set_range(&pages(&current), size, usize::MAX, false);
                data.resize(size, 0);
                meta["pages"] = pages_value(&kept);
            }
            "PageBlob_UpdateSequenceNumber" => {
                let given = number("x-ms-blob-sequence-number");
                let next = match header(input, "x-ms-sequence-number-action") {
                    Some("max") => given.map(|n| n.max(seq)),
                    Some("update") => given,
                    Some("increment") if given.is_none() => Some(seq + 1),
                    _ => None,
                };
                let Some(next) = next else {
                    return Ok(invalid_header(
                        method,
                        "The sequence number request is invalid.",
                    ));
                };
                meta["sequence"] = json!(next);
            }
            _ => {
                let range = header(input, "x-ms-range").or_else(|| header(input, "range"));
                let Some((a, b)) = range
                    .and_then(byte_range)
                    .filter(|(a, b)| a % PAGE == 0 && b % PAGE == 0)
                else {
                    return Ok(error(
                        method,
                        416,
                        "InvalidPageRange",
                        "The page range specified is invalid.",
                    ));
                };
                if b > data.len() {
                    return Ok(error(
                        method,
                        416,
                        "InvalidPageRange",
                        "The page range specified is invalid.",
                    ));
                }
                let clear = op == "PageBlob_ClearPages";
                let bytes = match op {
                    "PageBlob_ClearPages" => vec![0; b - a],
                    "PageBlob_UploadPagesFromURL" => match self.source(sb, input) {
                        Ok(d) => d,
                        Err(out) => return Ok(out),
                    },
                    _ => input.raw.to_vec(),
                };
                if bytes.len() != b - a || (!clear && bytes.len() > MAX_PAGE_WRITE) {
                    return Ok(invalid_header(
                        method,
                        "The content length does not match the page range.",
                    ));
                }
                data[a..b].copy_from_slice(&bytes);
                meta["pages"] = pages_value(&set_range(&pages(&current), a, b, !clear));
            }
        }
        if let Some(o) = meta.as_object_mut() {
            o.remove("md5");
        }
        let v = self
            .rewrite(sb, c, name, &current, data, meta)
            .map_err(store)?;
        let status = if matches!(op, "PageBlob_Resize" | "PageBlob_UpdateSequenceNumber") {
            200
        } else {
            201
        };
        let mut out = stamped(&v, status);
        out.headers
            .push(("x-ms-blob-sequence-number".into(), sequence(&v).to_string()));
        Ok(out)
    }

    /// `GetPageRanges` and its difference against an earlier snapshot.
    pub(crate) fn page_ranges(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let snapshot = input.query("snapshot");
        let v = match self.read_version(sb, &c.key, name, None, snapshot) {
            Ok(v) => v,
            Err(e) => return fail(method, e),
        };
        if kind(&v) != "PageBlob" {
            return Ok(invalid_type(method));
        }
        let window = header(input, "x-ms-range")
            .or_else(|| header(input, "range"))
            .and_then(byte_range)
            .unwrap_or((0, v.data.len()));
        let clip = |ranges: &[(usize, usize)]| -> Vec<(usize, usize)> {
            ranges
                .iter()
                .map(|&(s, e)| (s.max(window.0), e.min(window.1)))
                .filter(|(s, e)| s < e)
                .collect()
        };
        let mut entries: Vec<(usize, usize, &str)> = Vec::new();
        if let Some(previous) = input.query("prevsnapshot") {
            let Ok(old) = self.read_version(sb, &c.key, name, None, Some(previous)) else {
                return Ok(error(
                    method,
                    404,
                    "PreviousSnapshotNotFound",
                    "The previous snapshot is not found.",
                ));
            };
            let now = pages(&v);
            let before = pages(&old);
            let written =
                |r: &[(usize, usize)], at: usize| r.iter().any(|&(s, e)| at >= s && at < e);
            let (mut changed, mut cleared) = (Vec::new(), Vec::new());
            let end = v.data.len().max(old.data.len());
            let mut at = 0;
            while at < end {
                let (is, was) = (written(&now, at), written(&before, at));
                if is && (!was || old.data.get(at..at + PAGE) != v.data.get(at..at + PAGE)) {
                    changed = set_range(&changed, at, at + PAGE, true);
                } else if was && !is {
                    cleared = set_range(&cleared, at, at + PAGE, true);
                }
                at += PAGE;
            }
            entries.extend(clip(&changed).iter().map(|&(s, e)| (s, e, "PageRange")));
            entries.extend(clip(&cleared).iter().map(|&(s, e)| (s, e, "ClearRange")));
        } else {
            entries.extend(clip(&pages(&v)).iter().map(|&(s, e)| (s, e, "PageRange")));
        }
        entries.sort_unstable();
        let mut s = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><PageList>");
        for (a, b, tag) in entries {
            s.push_str(&format!(
                "<{tag}><Start>{a}</Start><End>{}</End></{tag}>",
                b - 1
            ));
        }
        s.push_str("<NextMarker /></PageList>");
        let mut out = xml(200, s);
        out.headers.push(("etag".into(), v.etag.clone()));
        out.headers
            .push(("last-modified".into(), http_date(v.modified)));
        out.headers
            .push(("x-ms-blob-content-length".into(), v.data.len().to_string()));
        Ok(out)
    }

    /// Incremental Copy: the source snapshot becomes the destination and one of its snapshots.
    pub(crate) fn copy_incremental(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let url = header(input, "x-ms-copy-source").unwrap_or_default();
        let source = copy_source(url).and_then(|s| {
            let key = Self::bucket_key(&s.account, &s.container);
            let snap = s.snapshot?;
            self.read_version(sb, &key, &s.blob, None, Some(&snap)).ok()
        });
        let Some(src) = source else {
            return Ok(error(
                method,
                404,
                "CannotVerifyCopySource",
                "The source must be an existing page blob snapshot.",
            ));
        };
        if kind(&src) != "PageBlob" {
            return Ok(invalid_type(method));
        }
        let id = self.host.ids.uuid().to_string();
        let mut meta = src.meta.clone();
        let size = src.data.len();
        meta["copy"] = json!({"id": id, "source": url, "status": "success",
            "progress": format!("{size}/{size}"), "completed": http_date(self.host.clock.now())});
        meta["incremental"] = json!(true);
        let v = match self.write(sb, c, name, src.data, meta, &conditions(input)) {
            Ok(v) => v,
            Err(e) => return fail(method, e),
        };
        self.take_snapshot(sb, c, name, &v, v.meta.clone())
            .map_err(store)?;
        let mut out = stamped(&v, 202);
        out.headers.push(("x-ms-copy-id".into(), id));
        out.headers
            .push(("x-ms-copy-status".into(), "success".into()));
        Ok(out)
    }

    fn take_snapshot(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        v: &Version,
        meta: Value,
    ) -> Result<String, ObjectError> {
        let taken: Vec<String> = self
            .snapshots(sb, c, name)
            .into_iter()
            .map(|v| v.id)
            .collect();
        let now = self.host.clock.now();
        let base = now
            .replace_nanosecond(0)
            .unwrap_or(now)
            .format(&Rfc3339)
            .unwrap_or_default()
            .trim_end_matches('Z')
            .to_string();
        let mut ticks = now.nanosecond() / 100;
        let id = loop {
            let id = format!("{base}.{ticks:07}Z");
            if !taken.contains(&id) {
                break id;
            }
            ticks += 1;
        };
        let obj = NewObject {
            data: v.data.clone(),
            etag: v.etag.clone(),
            meta,
            parts: Vec::new(),
            id: Some(id.clone()),
        };
        self.engine.put(
            sb,
            &snapshot_bucket(c),
            name,
            obj,
            Versioning::Enabled,
            &Conditions::default(),
        )?;
        Ok(id)
    }

    pub(crate) fn snapshot(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let current = match self.engine.get(sb, &c.key, name, None) {
            Ok(v) => v,
            Err(e) => return fail(method, e),
        };
        if let Err(p) = conditions(input).check(Some(&current), false) {
            return fail(method, ObjectError::Precondition(p));
        }
        let mut meta = current.meta.clone();
        let given = crate::metadata(input);
        if !given.is_empty() {
            meta["metadata"] = Value::Object(given);
        }
        let id = self
            .take_snapshot(sb, c, name, &current, meta)
            .map_err(store)?;
        let mut out = stamped(&current, 201);
        out.headers.push(("x-ms-snapshot".into(), id));
        if current.id != NULL_VERSION {
            out.headers
                .push(("x-ms-version-id".into(), current.id.clone()));
        }
        Ok(out)
    }

    pub(crate) fn tags(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let version = input.query("versionid").filter(|v| !v.is_empty());
        let current = match self.read_version(sb, &c.key, name, version, input.query("snapshot")) {
            Ok(v) => v,
            Err(e) => return fail(method, e),
        };
        if method != "PUT" {
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?><Tags>{}</Tags>",
                tag_set(&current.meta["tags"])
            );
            return Ok(xml(200, body));
        }
        let body = String::from_utf8_lossy(&input.raw).into_owned();
        let tags: Vec<(String, String)> = elements(&body, "Tag")
            .into_iter()
            .map(|t| {
                let text = |n| {
                    elements(t, n)
                        .first()
                        .map(|s| crate::objects::unesc(s))
                        .unwrap_or_default()
                };
                (text("Key"), text("Value"))
            })
            .collect();
        if !body.contains("<Tags") || !check_tags(&tags) {
            return Ok(error(
                method,
                400,
                "InvalidTags",
                "The tags specified are invalid.",
            ));
        }
        let value = tags_value(&tags);
        self.engine
            .update_meta(sb, &c.key, name, version, |m| m["tags"] = value)
            .map_err(store)?;
        Ok(ok(204))
    }

    /// Legal holds and immutability policies.
    pub(crate) fn immutability(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let version = input.query("versionid").filter(|v| !v.is_empty());
        let current = match self.engine.get(sb, &c.key, name, version) {
            Ok(v) => v,
            Err(e) => return fail(method, e),
        };
        let now = self.host.clock.now();
        let locked = current.meta["immutability_mode"] == "locked";
        let until = current.meta["immutable_until"]
            .as_str()
            .and_then(parse_http_date);
        let mut meta = current.meta.clone();
        let mut out = ok(200);
        match op {
            "Blob_SetLegalHold" => {
                let Some(hold) = header(input, "x-ms-legal-hold")
                    .and_then(|v| v.to_ascii_lowercase().parse::<bool>().ok())
                else {
                    return Ok(invalid_header(
                        method,
                        "x-ms-legal-hold must be true or false.",
                    ));
                };
                meta["legal_hold"] = json!(hold);
                out.headers
                    .push(("x-ms-legal-hold".into(), hold.to_string()));
            }
            "Blob_SetImmutabilityPolicy" => {
                let given = header(input, "x-ms-immutability-policy-until-date");
                let Some(date) = given.and_then(parse_http_date).filter(|t| *t > now) else {
                    return Ok(invalid_header(
                        method,
                        "The expiry date must be in the future.",
                    ));
                };
                let mode = header(input, "x-ms-immutability-policy-mode")
                    .unwrap_or("unlocked")
                    .to_ascii_lowercase();
                if !matches!(mode.as_str(), "unlocked" | "locked") {
                    return Ok(invalid_header(method, "The policy mode is invalid."));
                }
                if locked && (mode != "locked" || until.is_some_and(|u| date < u)) {
                    return Ok(locked_policy(method));
                }
                meta["immutable_until"] = json!(http_date(date));
                meta["immutability_mode"] = json!(mode);
                out.headers.push((
                    "x-ms-immutability-policy-until-date".into(),
                    http_date(date),
                ));
                out.headers
                    .push(("x-ms-immutability-policy-mode".into(), mode));
            }
            _ => {
                if locked && until.is_some_and(|u| u > now) {
                    return Ok(locked_policy(method));
                }
                if let Some(o) = meta.as_object_mut() {
                    o.remove("immutable_until");
                    o.remove("immutability_mode");
                }
            }
        }
        self.engine
            .update_meta(sb, &c.key, name, version, |m| *m = meta)
            .map_err(store)?;
        Ok(out)
    }

    /// Days a deleted blob stays restorable, when the account has soft delete on.
    pub(crate) fn soft_delete_days(
        crud: &CrudEngine,
        sb: &SandboxId,
        account: &str,
    ) -> Option<i64> {
        let account = account.to_ascii_lowercase();
        let xml = crud
            .get(sb, "blob_service", &format!("blobservice:{account}"))
            .and_then(|r| r.body["xml"].as_str().map(str::to_string));
        if let Some(policy) = xml
            .as_deref()
            .and_then(|x| elements(x, "DeleteRetentionPolicy").first().copied())
        {
            if elements(policy, "Enabled").first() == Some(&"true") {
                return Some(
                    elements(policy, "Days")
                        .first()
                        .and_then(|d| d.parse().ok())
                        .unwrap_or(7),
                );
            }
        }
        let suffix = format!("/storageaccounts/{account}/blobservices/default");
        let props = crud
            .list(sb, "service_properties", "")
            .into_iter()
            .find(|r| r.id.ends_with(&suffix))?;
        let policy = &props.body["deleteRetentionPolicy"];
        (policy["enabled"] == true).then(|| policy["days"].as_i64().unwrap_or(7))
    }

    /// Keeps a deleted blob or snapshot for Undelete.
    pub(crate) fn retain(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        v: &Version,
        snapshot: Option<&str>,
        days: i64,
    ) -> Result<(), ObjectError> {
        let mut meta = v.meta.clone();
        meta["deleted_at"] = json!(http_date(self.host.clock.now()));
        meta["retention_days"] = json!(days);
        meta["snapshot"] = json!(snapshot);
        let id = snapshot
            .map(str::to_string)
            .unwrap_or_else(|| "base".into());
        self.engine
            .delete(sb, &deleted_bucket(c), name, Some(&id), Versioning::Enabled)?;
        let obj = NewObject {
            data: v.data.clone(),
            etag: v.etag.clone(),
            meta,
            parts: Vec::new(),
            id: Some(id),
        };
        self.engine.put(
            sb,
            &deleted_bucket(c),
            name,
            obj,
            Versioning::Enabled,
            &Conditions::default(),
        )?;
        Ok(())
    }

    /// Soft-deleted blobs and snapshots still within their retention.
    pub(crate) fn deleted(&self, sb: &SandboxId, c: &Container) -> Vec<(String, Version)> {
        let now = self.host.clock.now();
        let q = ListQuery {
            max: usize::MAX,
            ..ListQuery::default()
        };
        self.engine
            .list_versions(sb, &deleted_bucket(c), &q)
            .items
            .into_iter()
            .map(|i| (i.key, i.version))
            .filter(|(_, v)| {
                let days = v.meta["retention_days"].as_i64().unwrap_or(0);
                v.meta["deleted_at"]
                    .as_str()
                    .and_then(parse_http_date)
                    .is_some_and(|t| now < t + Duration::days(days))
            })
            .collect()
    }

    pub(crate) fn undelete(
        &self,
        sb: &SandboxId,
        c: &Container,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let held: Vec<Version> = self
            .deleted(sb, c)
            .into_iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v)
            .collect();
        if held.is_empty() && self.engine.get(sb, &c.key, name, None).is_err() {
            return Ok(not_found(method));
        }
        for v in held {
            let mut meta = v.meta.clone();
            let snapshot = meta["snapshot"].as_str().map(str::to_string);
            if let Some(o) = meta.as_object_mut() {
                o.remove("deleted_at");
                o.remove("retention_days");
                o.remove("snapshot");
            }
            let (bucket, id, versioning) = match snapshot {
                Some(s) => (snapshot_bucket(c), Some(s), Versioning::Enabled),
                None => {
                    if self.engine.get(sb, &c.key, name, None).is_ok() {
                        continue;
                    }
                    (c.key.clone(), None, c.versioning)
                }
            };
            let obj = NewObject {
                data: v.data,
                etag: v.etag,
                meta,
                parts: Vec::new(),
                id,
            };
            self.engine
                .put(sb, &bucket, name, obj, versioning, &Conditions::default())
                .map_err(store)?;
            self.engine
                .delete(
                    sb,
                    &deleted_bucket(c),
                    name,
                    Some(&v.id),
                    Versioning::Enabled,
                )
                .map_err(store)?;
        }
        Ok(ok(200))
    }
}

fn locked_policy(method: &str) -> OpOutput {
    error(
        method,
        409,
        "BlobImmutableDueToPolicy",
        "A locked immutability policy can only be extended.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_ranges_merge_and_split() {
        let r = set_range(&[], 0, 1024, true);
        assert_eq!(set_range(&r, 1024, 1536, true), vec![(0, 1536)]);
        assert_eq!(set_range(&r, 0, 512, false), vec![(512, 1024)]);
        assert_eq!(set_range(&r, 512, usize::MAX, false), vec![(0, 512)]);
    }
}
