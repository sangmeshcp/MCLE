//! S3 object operations on the shared object engine.

use crate::{
    err, escape, lifecycle, md5, protect, tag_set, tags_from_body, xml_output, Change, Encryption,
    S3Objects, NS,
};
use mcle_engine_object::{
    parse_range, Conditions, Deleted, ListQuery, Listed, NewObject, ObjectError, Part,
    Precondition, Version, Versioning,
};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::util::{percent_decode, percent_encode};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};
use time::format_description::well_known::{Rfc2822, Rfc3339};
use time::OffsetDateTime;

/// S3's minimum size for every part of a multipart upload but the last.
const MIN_PART: u64 = 5 * 1024 * 1024;
const OWNER: &str = "<Owner><ID>75aa57f09aa0c8caeab4f8c24e99d10f8e7faeebf76c078efc7c6caea54ba06a</ID><DisplayName>mcle</DisplayName></Owner>";
const XML_DECL: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n";

fn iso(t: OffsetDateTime) -> String {
    let t = t.replace_nanosecond(0).unwrap_or(t);
    t.format(&Rfc3339).unwrap_or_default().replace('Z', ".000Z")
}

fn http_date(t: OffsetDateTime) -> String {
    t.format(&Rfc2822)
        .unwrap_or_default()
        .replace("+0000", "GMT")
}

fn parse_http_date(s: &str) -> Option<OffsetDateTime> {
    let s = s.trim().replace("GMT", "+0000");
    OffsetDateTime::parse(&s, &Rfc2822)
        .or_else(|_| OffsetDateTime::parse(&s, &Rfc3339))
        .ok()
}

fn hex_bytes(h: &str) -> Vec<u8> {
    (0..h.len() / 2)
        .filter_map(|i| u8::from_str_radix(h.get(i * 2..i * 2 + 2)?, 16).ok())
        .collect()
}

fn md5_etag(data: &[u8]) -> String {
    format!("\"{}\"", md5::hex(data))
}

/// `"<md5 of the parts' binary MD5s>-<count>"`, S3's multipart ETag.
fn multipart_etag(parts: &[&Part]) -> String {
    let joined: Vec<u8> = parts
        .iter()
        .flat_map(|p| hex_bytes(p.etag.trim_matches('"')))
        .collect();
    format!("\"{}-{}\"", md5::hex(&joined), parts.len())
}

fn body_bytes(input: &OpInput) -> Result<Vec<u8>, CloudError> {
    if crate::chunked::is_chunked(&input.headers) {
        crate::chunked::decode(&input.raw).ok_or_else(|| {
            CloudError::invalid("malformed aws-chunked body").with_code("IncompleteBody")
        })
    } else {
        Ok(input.raw.to_vec())
    }
}

fn conditions(input: &OpInput, prefix: &str) -> Conditions {
    let h = |n: &str| input.header(&format!("{prefix}{n}")).map(str::to_string);
    Conditions {
        if_match: h("if-match"),
        if_none_match: h("if-none-match"),
        if_modified_since: h("if-modified-since").and_then(|d| parse_http_date(&d)),
        if_unmodified_since: h("if-unmodified-since").and_then(|d| parse_http_date(&d)),
    }
}

/// Members of an XML list that may have parsed as one object or an array.
fn list(v: Option<&Value>) -> Vec<&Value> {
    match v {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(v @ Value::Object(_)) => vec![v],
        _ => Vec::new(),
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

/// The meta kept with each version, from the request headers.
fn meta_from(input: &OpInput) -> Value {
    let h = |n: &str| input.header(n).map(str::to_string);
    let mut metadata = Map::new();
    for (k, v) in &input.headers {
        if let Some(m) = k.to_ascii_lowercase().strip_prefix("x-amz-meta-") {
            metadata.insert(m.to_string(), json!(v));
        }
    }
    json!({
        "ContentType": h("content-type").unwrap_or_else(|| "binary/octet-stream".into()),
        "CacheControl": h("cache-control"),
        "ContentEncoding": h("content-encoding").and_then(|e| crate::chunked::content_encoding(&e)),
        "ContentDisposition": h("content-disposition"),
        "ContentLanguage": h("content-language"),
        "Expires": h("expires"),
        "WebsiteRedirectLocation": h("x-amz-website-redirect-location"),
        "Metadata": metadata,
        "Tags": tag_set(input.header("x-amz-tagging")),
        "StorageClass": h("x-amz-storage-class").unwrap_or_else(|| "STANDARD".into()),
    })
}

fn encryption_headers(meta: &Value) -> Vec<(String, String)> {
    let e = &meta["Encryption"];
    let mut h = Vec::new();
    for (field, name) in [
        ("Algorithm", "x-amz-server-side-encryption"),
        ("Key", "x-amz-server-side-encryption-aws-kms-key-id"),
        (
            "BucketKey",
            "x-amz-server-side-encryption-bucket-key-enabled",
        ),
    ] {
        if let Some(v) = e[field].as_str() {
            h.push((name.into(), v.into()));
        }
    }
    h
}

fn storage_class(v: &Version) -> &str {
    v.meta["StorageClass"].as_str().unwrap_or("STANDARD")
}

/// An S3 error document; used where the error carries headers, which `CloudError` cannot.
fn error_output(
    ctx: &RequestContext,
    status: u16,
    code: &str,
    message: &str,
    headers: Vec<(String, String)>,
    head: bool,
) -> OpOutput {
    let mut out = if head {
        OpOutput::empty(status)
    } else {
        xml_output(
            status,
            format!(
                "{XML_DECL}<Error><Code>{code}</Code><Message>{}</Message><RequestId>{}</RequestId></Error>",
                escape(message),
                ctx.request_id
            ),
        )
    };
    out.headers.extend(headers);
    out
}

fn no_such_key() -> CloudError {
    err(
        ErrorKind::NotFound,
        "NoSuchKey",
        "The specified key does not exist.",
    )
    .with_status(404)
}

fn object_error(e: ObjectError) -> CloudError {
    match e {
        ObjectError::NoSuchKey | ObjectError::DeleteMarker(_) => no_such_key(),
        ObjectError::NoSuchVersion => err(
            ErrorKind::NotFound,
            "NoSuchVersion",
            "The specified version does not exist.",
        )
        .with_status(404),
        ObjectError::Precondition(_) => precondition_failed(),
        ObjectError::NoSuchUpload => err(
            ErrorKind::NotFound,
            "NoSuchUpload",
            "The specified upload does not exist. The upload ID may be invalid, or the upload may have been aborted or completed.",
        )
        .with_status(404),
        ObjectError::InvalidPart(_) => err(
            ErrorKind::InvalidArgument,
            "InvalidPart",
            "One or more of the specified parts could not be found. The part might not have been uploaded, or the specified entity tag might not have matched the part's entity tag.",
        )
        .with_status(400),
        ObjectError::InvalidPartOrder => err(
            ErrorKind::InvalidArgument,
            "InvalidPartOrder",
            "The list of parts was not in ascending order. The parts list must be specified in order by part number.",
        )
        .with_status(400),
        ObjectError::EntityTooSmall(_) => err(
            ErrorKind::InvalidArgument,
            "EntityTooSmall",
            "Your proposed upload is smaller than the minimum allowed object size.",
        )
        .with_status(400),
        ObjectError::Store(m) => CloudError::internal(m),
    }
}

fn precondition_failed() -> CloudError {
    err(
        ErrorKind::InvalidArgument,
        "PreconditionFailed",
        "At least one of the pre-conditions you specified did not hold",
    )
    .with_status(412)
}

fn invalid(code: &str, msg: &str) -> CloudError {
    err(ErrorKind::InvalidArgument, code, msg).with_status(400)
}

/// `encoding-type=url` percent-encodes keys and prefixes in listings.
struct Enc(bool);

impl Enc {
    fn of(input: &OpInput) -> Self {
        Enc(input.query("encoding-type") == Some("url"))
    }
    fn s(&self, v: &str) -> String {
        if self.0 {
            percent_encode(v).replace("%2F", "/")
        } else {
            escape(v)
        }
    }
    fn tag(&self) -> &'static str {
        if self.0 {
            "<EncodingType>url</EncodingType>"
        } else {
            ""
        }
    }
}

fn opt(tag: &str, v: Option<&str>, enc: &Enc) -> String {
    v.filter(|v| !v.is_empty())
        .map(|v| format!("<{tag}>{}</{tag}>", enc.s(v)))
        .unwrap_or_default()
}

fn prefixes(l: &[String], enc: &Enc) -> String {
    l.iter()
        .map(|p| {
            format!(
                "<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>",
                enc.s(p)
            )
        })
        .collect()
}

fn max_keys(input: &OpInput, name: &str) -> Result<usize, CloudError> {
    match input.query(name) {
        None => Ok(1000),
        Some(v) => v.parse::<usize>().map(|n| n.min(1000)).map_err(|_| {
            invalid(
                "InvalidArgument",
                &format!("Provided {name} not an integer or within integer range"),
            )
        }),
    }
}

impl S3Objects {
    fn object_headers(v: &Version, versioning: Versioning) -> Vec<(String, String)> {
        let m = &v.meta;
        let mut h = vec![
            ("etag".to_string(), v.etag.clone()),
            ("last-modified".to_string(), http_date(v.modified)),
            ("accept-ranges".to_string(), "bytes".to_string()),
        ];
        for (field, name) in [
            ("CacheControl", "cache-control"),
            ("ContentEncoding", "content-encoding"),
            ("ContentDisposition", "content-disposition"),
            ("ContentLanguage", "content-language"),
            ("Expires", "expires"),
            ("WebsiteRedirectLocation", "x-amz-website-redirect-location"),
        ] {
            if let Some(val) = m[field].as_str() {
                h.push((name.into(), val.into()));
            }
        }
        if storage_class(v) != "STANDARD" {
            h.push(("x-amz-storage-class".into(), storage_class(v).into()));
        }
        for (k, val) in m["Metadata"].as_object().into_iter().flatten() {
            h.push((format!("x-amz-meta-{k}"), text(val)));
        }
        let tags = m["Tags"].as_array().map(Vec::len).unwrap_or(0);
        if tags > 0 {
            h.push(("x-amz-tagging-count".into(), tags.to_string()));
        }
        h.extend(encryption_headers(m));
        if versioning != Versioning::Unversioned {
            h.push(("x-amz-version-id".into(), v.id.clone()));
        }
        h
    }

    /// `meta_from` with the encryption the request asks for, else the bucket's default.
    fn new_meta(&self, ctx: &RequestContext, bucket: &str, input: &OpInput) -> Value {
        let mut meta = meta_from(input);
        // With a customer-provided key S3 reports the customer algorithm instead.
        let own_key = "x-amz-server-side-encryption-customer-algorithm";
        if input.header(own_key).is_some() {
            return meta;
        }
        if let Some(default) = self.buckets.encryption(ctx, bucket) {
            let e = match input.header("x-amz-server-side-encryption") {
                Some(algorithm) => Encryption {
                    algorithm: algorithm.to_string(),
                    key: input
                        .header("x-amz-server-side-encryption-aws-kms-key-id")
                        .map(str::to_string),
                    bucket_key: input
                        .header("x-amz-server-side-encryption-bucket-key-enabled")
                        .is_some_and(|v| v.eq_ignore_ascii_case("true")),
                },
                None => default,
            };
            let kms = e.algorithm.starts_with("aws:kms");
            meta["Encryption"] = json!({
                "Algorithm": e.algorithm,
                "Key": e.key.filter(|_| kms),
                "BucketKey": (kms && e.bucket_key).then_some("true"),
            });
        }
        meta
    }

    fn checked_meta(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let mut meta = self.new_meta(ctx, bucket, input);
        self.buckets.new_object(ctx, bucket, input, &mut meta)?;
        Ok(meta)
    }

    /// Refuses the removal of a version that object lock protects.
    fn unlocked(
        &self,
        ctx: &RequestContext,
        b: &str,
        key: &str,
        version: Option<&str>,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        let Some(id) = version else { return Ok(()) };
        let entry = self.objects.entry(&ctx.sandbox, b, key).unwrap_or_default();
        let held = entry.versions.iter().find(|v| v.id == id);
        if held.is_some_and(|v| protect::locked(v, self.clock.now(), protect::bypasses(input))) {
            return Err(protect::locked_error());
        }
        Ok(())
    }

    /// Serves object operation `op` (S3's operation name) on `bucket` and `key`.
    pub fn serve(
        &self,
        ctx: &RequestContext,
        op: &str,
        bucket: &str,
        key: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = self.buckets.key(ctx, bucket)?;
        let versioning = self.buckets.versioning(ctx, bucket);
        if let Some(config) = self.buckets.lifecycle(ctx, bucket) {
            let expired = lifecycle::sweep(&self.objects, &ctx.sandbox, &b, versioning, &config);
            if !expired.is_empty() {
                self.buckets.changed(ctx, bucket, expired);
            }
        }
        let mut changes = Vec::new();
        let out = self.serve_op(ctx, op, bucket, key, input, &mut changes)?;
        if !changes.is_empty() {
            self.buckets.changed(ctx, bucket, changes);
        }
        Ok(out)
    }

    fn created(event: &'static str, key: &str, v: &Version, versioning: Versioning) -> Change {
        Change {
            event,
            key: key.to_string(),
            version: (versioning != Versioning::Unversioned).then(|| v.id.clone()),
            size: Some(v.size()),
            etag: Some(v.etag.trim_matches('"').to_string()),
        }
    }

    /// `explicit`: the request named the version to remove.
    fn removed(key: &str, d: &Deleted, explicit: bool) -> Change {
        Change {
            event: if d.delete_marker && !explicit {
                "ObjectRemoved:DeleteMarkerCreated"
            } else {
                "ObjectRemoved:Delete"
            },
            key: key.to_string(),
            version: d.version.clone(),
            size: None,
            etag: None,
        }
    }

    fn serve_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        bucket: &str,
        key: &str,
        input: &OpInput,
        changes: &mut Vec<Change>,
    ) -> Result<OpOutput, CloudError> {
        let (bucket, key) = (bucket.to_string(), key.to_string());
        let b = self.buckets.key(ctx, &bucket)?;
        let versioning = self.buckets.versioning(ctx, &bucket);
        let version_id = input.query("versionId").filter(|v| !v.is_empty());
        let sb = &ctx.sandbox;
        match op {
            "PutObject" => {
                let data = body_bytes(input)?;
                let obj = NewObject {
                    etag: md5_etag(&data),
                    data,
                    meta: self.checked_meta(ctx, &bucket, input)?,
                    parts: Vec::new(),
                    id: None,
                };
                let v = self
                    .objects
                    .put(sb, &b, &key, obj, versioning, &conditions(input, ""))
                    .map_err(object_error)?;
                changes.push(Self::created("ObjectCreated:Put", &key, &v, versioning));
                Ok(self.write_output(OpOutput::empty(200), &v, versioning))
            }
            "CopyObject" => {
                let out = self.copy_object(ctx, &bucket, &key, input, versioning)?;
                if let Ok(v) = self.objects.get(sb, &b, &key, None) {
                    changes.push(Self::created("ObjectCreated:Copy", &key, &v, versioning));
                }
                Ok(out)
            }
            "GetObject" | "HeadObject" => self.read_object(
                ctx,
                &b,
                &key,
                version_id,
                input,
                versioning,
                op == "HeadObject",
            ),
            "DeleteObject" => {
                self.unlocked(ctx, &b, &key, version_id, input)?;
                let d = self
                    .objects
                    .delete(sb, &b, &key, version_id, versioning)
                    .map_err(object_error)?;
                changes.push(Self::removed(&key, &d, version_id.is_some()));
                Ok(delete_headers(OpOutput::empty(204), &d))
            }
            "DeleteObjects" => self.delete_objects(ctx, &b, input, versioning, changes),
            "GetObjectTagging" => {
                let v = self.version(ctx, &b, &key, version_id)?;
                let tags: String = v.meta["Tags"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|t| {
                        format!(
                            "<Tag><Key>{}</Key><Value>{}</Value></Tag>",
                            escape(&text(&t["Key"])),
                            escape(&text(&t["Value"]))
                        )
                    })
                    .collect();
                let mut out = xml_output(
                    200,
                    format!("{XML_DECL}<Tagging xmlns=\"{NS}\"><TagSet>{tags}</TagSet></Tagging>"),
                );
                if versioning != Versioning::Unversioned {
                    out.headers.push(("x-amz-version-id".into(), v.id));
                }
                Ok(out)
            }
            "PutObjectTagging" | "DeleteObjectTagging" => {
                let tags = if op == "PutObjectTagging" {
                    let t = tags_from_body(&input.body);
                    if t.as_array().is_some_and(|a| a.len() > 10) {
                        return Err(invalid(
                            "BadRequest",
                            "Object tags cannot be greater than 10",
                        ));
                    }
                    t
                } else {
                    json!([])
                };
                let v = self
                    .objects
                    .update_meta(sb, &b, &key, version_id, |m| m["Tags"] = tags)
                    .map_err(|e| self.missing(e))?;
                changes.push(Change {
                    event: if op == "PutObjectTagging" {
                        "ObjectTagging:Put"
                    } else {
                        "ObjectTagging:Delete"
                    },
                    key: key.clone(),
                    version: (versioning != Versioning::Unversioned).then(|| v.id.clone()),
                    size: Some(v.size()),
                    etag: Some(v.etag.trim_matches('"').to_string()),
                });
                let mut out = OpOutput::empty(if op == "PutObjectTagging" { 200 } else { 204 });
                if versioning != Versioning::Unversioned {
                    out.headers.push(("x-amz-version-id".into(), v.id));
                }
                Ok(out)
            }
            "ListObjects" | "ListObjectsV2" => self.list_objects(ctx, &bucket, &b, op, input),
            "ListObjectVersions" => self.list_versions(&bucket, &b, ctx, input),
            "CreateMultipartUpload" => {
                let meta = self.checked_meta(ctx, &bucket, input)?;
                let encryption = encryption_headers(&meta);
                let up = self
                    .objects
                    .create_upload(sb, &b, &key, meta)
                    .map_err(object_error)?;
                let mut out = xml_output(200, format!(
                    "{XML_DECL}<InitiateMultipartUploadResult xmlns=\"{NS}\"><Bucket>{}</Bucket><Key>{}</Key><UploadId>{}</UploadId></InitiateMultipartUploadResult>",
                    escape(&bucket), escape(&key), up.id
                ));
                out.headers.extend(encryption);
                Ok(out)
            }
            "UploadPart" | "UploadPartCopy" => {
                let upload = input.query("uploadId").unwrap_or_default();
                let n: u32 = input
                    .query("partNumber")
                    .and_then(|n| n.parse().ok())
                    .filter(|n| (1..=10000).contains(n))
                    .ok_or_else(|| {
                        invalid(
                            "InvalidArgument",
                            "Part number must be an integer between 1 and 10000, inclusive",
                        )
                    })?;
                let up = self.objects.upload(sb, &b, upload).map_err(object_error)?;
                if up.key != key {
                    return Err(object_error(ObjectError::NoSuchUpload));
                }
                if op == "UploadPart" {
                    let data = body_bytes(input)?;
                    let part = self
                        .objects
                        .put_part(sb, &b, upload, n, data.clone(), md5_etag(&data))
                        .map_err(object_error)?;
                    return Ok(OpOutput::empty(200).with_header("etag", part.etag));
                }
                let (src, src_version) = self.copy_source(ctx, input)?;
                let range = input
                    .header("x-amz-copy-source-range")
                    .map(|r| {
                        parse_range(Some(r), src.size()).map_err(|_| {
                            invalid("InvalidArgument", "The x-amz-copy-source-range value must be of the form bytes=first-last where first and last are the zero-based offsets of the first and last bytes to copy")
                        })
                    })
                    .transpose()?
                    .flatten();
                let data = match range {
                    Some((s, e)) => src.data[s as usize..=e as usize].to_vec(),
                    None => src.data.clone(),
                };
                let part = self
                    .objects
                    .put_part(sb, &b, upload, n, data.clone(), md5_etag(&data))
                    .map_err(object_error)?;
                let mut out = xml_output(200, format!(
                    "{XML_DECL}<CopyPartResult xmlns=\"{NS}\"><LastModified>{}</LastModified><ETag>{}</ETag></CopyPartResult>",
                    iso(part.modified), escape(&part.etag)
                ));
                if let Some(v) = src_version {
                    out.headers.push(("x-amz-copy-source-version-id".into(), v));
                }
                Ok(out)
            }
            "CompleteMultipartUpload" => {
                let upload = input.query("uploadId").unwrap_or_default();
                let chosen: Vec<(u32, String)> =
                    list(input.body.pointer("/CompleteMultipartUpload/Part"))
                        .into_iter()
                        .map(|p| {
                            (
                                text(&p["PartNumber"]).parse().unwrap_or(0),
                                text(&p["ETag"]),
                            )
                        })
                        .collect();
                if chosen.is_empty() {
                    return Err(invalid(
                        "MalformedXML",
                        "The XML you provided was not well-formed or did not validate against our published schema",
                    ));
                }
                let cond = conditions(input, "");
                if !cond.is_empty() {
                    let current = self.objects.entry(sb, &b, &key);
                    cond.check(current.as_ref().and_then(|e| e.latest()), false)
                        .map_err(|_| precondition_failed())?;
                }
                let v = self
                    .objects
                    .complete_upload(
                        sb,
                        &b,
                        upload,
                        &chosen,
                        MIN_PART,
                        multipart_etag,
                        versioning,
                    )
                    .map_err(object_error)?;
                changes.push(Self::created(
                    "ObjectCreated:CompleteMultipartUpload",
                    &key,
                    &v,
                    versioning,
                ));
                let location = format!(
                    "{}/{}/{}",
                    ctx.public_base_url,
                    bucket,
                    percent_encode(&key).replace("%2F", "/")
                );
                let out = xml_output(200, format!(
                    "{XML_DECL}<CompleteMultipartUploadResult xmlns=\"{NS}\"><Location>{}</Location><Bucket>{}</Bucket><Key>{}</Key><ETag>{}</ETag></CompleteMultipartUploadResult>",
                    escape(&location), escape(&bucket), escape(&key), escape(&v.etag)
                ));
                Ok(self.write_output(out, &v, versioning))
            }
            "AbortMultipartUpload" => {
                let upload = input.query("uploadId").unwrap_or_default();
                self.objects
                    .abort_upload(sb, &b, upload)
                    .map_err(object_error)?;
                Ok(OpOutput::empty(204))
            }
            "ListParts" => {
                let upload = input.query("uploadId").unwrap_or_default();
                let up = self.objects.upload(sb, &b, upload).map_err(object_error)?;
                let marker: u32 = input
                    .query("part-number-marker")
                    .and_then(|m| m.parse().ok())
                    .unwrap_or(0);
                let max = max_keys(input, "max-parts")?;
                let rest: Vec<&Part> = up.parts.values().filter(|p| p.number > marker).collect();
                let page = &rest[..rest.len().min(max)];
                let truncated = rest.len() > page.len();
                let parts: String = page
                    .iter()
                    .map(|p| format!(
                        "<Part><PartNumber>{}</PartNumber><LastModified>{}</LastModified><ETag>{}</ETag><Size>{}</Size></Part>",
                        p.number, iso(p.modified), escape(&p.etag), p.data.len()
                    ))
                    .collect();
                let next = page.last().map(|p| p.number).unwrap_or(marker);
                let sc = up.meta["StorageClass"].as_str().unwrap_or("STANDARD");
                Ok(xml_output(200, format!(
                    "{XML_DECL}<ListPartsResult xmlns=\"{NS}\"><Bucket>{}</Bucket><Key>{}</Key><UploadId>{}</UploadId><PartNumberMarker>{marker}</PartNumberMarker><NextPartNumberMarker>{next}</NextPartNumberMarker><MaxParts>{max}</MaxParts><IsTruncated>{truncated}</IsTruncated>{parts}<Initiator><ID>75aa57f09aa0c8caeab4f8c24e99d10f8e7faeebf76c078efc7c6caea54ba06a</ID><DisplayName>mcle</DisplayName></Initiator>{OWNER}<StorageClass>{sc}</StorageClass></ListPartsResult>",
                    escape(&bucket), escape(&up.key), up.id
                )))
            }
            "ListMultipartUploads" => {
                let prefix = input.query("prefix").unwrap_or_default();
                let key_marker = input.query("key-marker").unwrap_or_default();
                let max = max_keys(input, "max-uploads")?;
                let enc = Enc::of(input);
                let all: Vec<_> = self
                    .objects
                    .uploads(sb, &b)
                    .into_iter()
                    .filter(|u| u.key.starts_with(prefix) && u.key.as_str() > key_marker)
                    .collect();
                let page = &all[..all.len().min(max)];
                let uploads: String = page
                    .iter()
                    .map(|u| format!(
                        "<Upload><Key>{}</Key><UploadId>{}</UploadId><Initiator><ID>75aa57f09aa0c8caeab4f8c24e99d10f8e7faeebf76c078efc7c6caea54ba06a</ID><DisplayName>mcle</DisplayName></Initiator>{OWNER}<StorageClass>{}</StorageClass><Initiated>{}</Initiated></Upload>",
                        enc.s(&u.key), u.id, u.meta["StorageClass"].as_str().unwrap_or("STANDARD"), iso(u.initiated)
                    ))
                    .collect();
                let truncated = all.len() > page.len();
                let next = page
                    .last()
                    .map(|u| format!("<NextKeyMarker>{}</NextKeyMarker><NextUploadIdMarker>{}</NextUploadIdMarker>", enc.s(&u.key), u.id))
                    .unwrap_or_default();
                Ok(xml_output(200, format!(
                    "{XML_DECL}<ListMultipartUploadsResult xmlns=\"{NS}\"><Bucket>{}</Bucket><KeyMarker>{}</KeyMarker><UploadIdMarker></UploadIdMarker>{next}{}<MaxUploads>{max}</MaxUploads><IsTruncated>{truncated}</IsTruncated>{uploads}{}</ListMultipartUploadsResult>",
                    escape(&bucket), enc.s(key_marker), opt("Prefix", Some(prefix), &enc), enc.tag()
                )))
            }
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }

    /// NoSuchKey/NoSuchVersion for updates, MethodNotAllowed is only for reads of markers.
    fn missing(&self, e: ObjectError) -> CloudError {
        match e {
            ObjectError::DeleteMarker(_) => no_such_key(),
            e => object_error(e),
        }
    }

    fn version(
        &self,
        ctx: &RequestContext,
        b: &str,
        key: &str,
        id: Option<&str>,
    ) -> Result<Version, CloudError> {
        self.objects
            .get(&ctx.sandbox, b, key, id)
            .map_err(|e| self.missing(e))
    }

    fn write_output(&self, mut out: OpOutput, v: &Version, versioning: Versioning) -> OpOutput {
        if !out.headers.iter().any(|(k, _)| k == "etag") {
            out.headers.push(("etag".into(), v.etag.clone()));
        }
        if versioning != Versioning::Unversioned {
            out.headers.push(("x-amz-version-id".into(), v.id.clone()));
        }
        out.headers.extend(encryption_headers(&v.meta));
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn read_object(
        &self,
        ctx: &RequestContext,
        b: &str,
        key: &str,
        version_id: Option<&str>,
        input: &OpInput,
        versioning: Versioning,
        head: bool,
    ) -> Result<OpOutput, CloudError> {
        let v = match self.objects.get(&ctx.sandbox, b, key, version_id) {
            Ok(v) => v,
            Err(ObjectError::DeleteMarker(id)) => {
                let headers = vec![
                    ("x-amz-delete-marker".to_string(), "true".to_string()),
                    ("x-amz-version-id".to_string(), id),
                ];
                return Ok(if version_id.is_some() {
                    let mut h = headers;
                    h.push(("allow".into(), "DELETE".into()));
                    error_output(
                        ctx,
                        405,
                        "MethodNotAllowed",
                        "The specified method is not allowed against this resource.",
                        h,
                        head,
                    )
                } else {
                    error_output(
                        ctx,
                        404,
                        "NoSuchKey",
                        "The specified key does not exist.",
                        headers,
                        head,
                    )
                });
            }
            Err(e) => return Err(object_error(e)),
        };
        let mut headers = Self::object_headers(&v, versioning);
        if self.buckets.enforces_archive() {
            if !head && protect::cold(&v, self.clock.now()) {
                return Err(protect::cold_error());
            }
            let now = self.clock.now();
            let restored = v.meta["Restore"].as_str().and_then(protect::time);
            if let Some(expiry) = restored.filter(|e| *e > now) {
                headers.push((
                    "x-amz-restore".into(),
                    format!(
                        "ongoing-request=\"false\", expiry-date=\"{}\"",
                        http_date(expiry)
                    ),
                ));
            }
        }
        match conditions(input, "").check(Some(&v), true) {
            Ok(()) => {}
            Err(Precondition::NotModified) => {
                headers.retain(|(k, _)| {
                    matches!(k.as_str(), "etag" | "last-modified" | "x-amz-version-id")
                });
                let mut out = OpOutput::empty(304);
                out.headers = headers;
                return Ok(out);
            }
            Err(Precondition::Failed) => return Err(precondition_failed()),
        }
        let size = v.size();
        let mut status = 200;
        let mut range = None;
        if let Some(n) = input.query("partNumber") {
            let n: usize = n.parse().map_err(|_| {
                invalid(
                    "InvalidArgument",
                    "Part number must be an integer between 1 and 10000, inclusive",
                )
            })?;
            let r = if v.parts.is_empty() {
                (n == 1).then(|| (0, size.saturating_sub(1)))
            } else {
                v.part_range(n)
            };
            let Some(r) = r else {
                return Ok(error_output(
                    ctx,
                    416,
                    "InvalidPartNumber",
                    "The requested partnumber is not satisfiable",
                    Vec::new(),
                    head,
                ));
            };
            headers.push((
                "x-amz-mp-parts-count".into(),
                v.parts.len().max(1).to_string(),
            ));
            range = Some(r);
            status = 206;
        } else {
            match parse_range(input.header("range"), size) {
                Ok(Some(r)) => {
                    range = Some(r);
                    status = 206;
                }
                Ok(None) => {}
                Err(_) => {
                    let h = vec![("content-range".to_string(), format!("bytes */{size}"))];
                    return Ok(error_output(
                        ctx,
                        416,
                        "InvalidRange",
                        "The requested range is not satisfiable",
                        h,
                        head,
                    ));
                }
            }
        }
        let data = match range {
            Some((s, e)) if size > 0 => {
                headers.push(("content-range".into(), format!("bytes {s}-{e}/{size}")));
                v.data[s as usize..=e as usize].to_vec()
            }
            _ => v.data.clone(),
        };
        let mut content_type = v.meta["ContentType"]
            .as_str()
            .unwrap_or("binary/octet-stream")
            .to_string();
        for (q, h) in [
            ("response-cache-control", "cache-control"),
            ("response-content-disposition", "content-disposition"),
            ("response-content-encoding", "content-encoding"),
            ("response-content-language", "content-language"),
            ("response-expires", "expires"),
        ] {
            if let Some(val) = input.query(q) {
                headers.retain(|(k, _)| k != h);
                headers.push((h.into(), val.into()));
            }
        }
        if let Some(ct) = input.query("response-content-type") {
            content_type = ct.to_string();
        }
        if head {
            headers.push(("content-type".into(), content_type));
            headers.push(("content-length".into(), data.len().to_string()));
            let mut out = OpOutput::empty(status);
            out.headers = headers;
            return Ok(out);
        }
        Ok(OpOutput {
            status,
            headers,
            body: Body::Bytes {
                content_type,
                data: data.into(),
            },
        })
    }

    /// The source named by `x-amz-copy-source` (`bucket/key[?versionId=…]`, URL-encoded), after
    /// its `x-amz-copy-source-if-*` conditions.
    fn copy_source(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(Version, Option<String>), CloudError> {
        let raw = input.header("x-amz-copy-source").unwrap_or_default();
        let (path, query) = raw.split_once('?').unwrap_or((raw, ""));
        let path = percent_decode(path);
        let path = path.trim_start_matches('/');
        let (sb_name, sk) = path.split_once('/').ok_or_else(|| {
            invalid(
                "InvalidArgument",
                "Copy Source must mention the source bucket and key: sourcebucket/sourcekey",
            )
        })?;
        let version = query
            .split('&')
            .find_map(|kv| kv.strip_prefix("versionId="))
            .map(percent_decode);
        let src_bucket = self.buckets.key(ctx, sb_name)?;
        let v = self
            .objects
            .get(&ctx.sandbox, &src_bucket, sk, version.as_deref())
            .map_err(|e| match e {
                ObjectError::DeleteMarker(_) if version.is_some() => invalid(
                    "InvalidRequest",
                    "The source of a copy request may not specifically refer to a delete marker by version id.",
                ),
                e => self.missing(e),
            })?;
        conditions(input, "x-amz-copy-source-")
            .check(Some(&v), false)
            .map_err(|_| precondition_failed())?;
        if self.buckets.enforces_archive() && protect::cold(&v, self.clock.now()) {
            return Err(protect::cold_error());
        }
        let reported = (self.buckets.versioning(ctx, sb_name) != Versioning::Unversioned)
            .then(|| v.id.clone());
        Ok((v, reported))
    }

    fn copy_object(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        key: &str,
        input: &OpInput,
        versioning: Versioning,
    ) -> Result<OpOutput, CloudError> {
        let (src, src_version) = self.copy_source(ctx, input)?;
        let replace_meta = input.header("x-amz-metadata-directive") == Some("REPLACE");
        let replace_tags = input.header("x-amz-tagging-directive") == Some("REPLACE");
        let raw = input.header("x-amz-copy-source").unwrap_or_default();
        let same = percent_decode(raw.split('?').next().unwrap_or(raw)).trim_start_matches('/')
            == format!("{bucket}/{key}");
        let changes_storage = input
            .header("x-amz-storage-class")
            .is_some_and(|c| c != storage_class(&src));
        let encrypts = input.header("x-amz-server-side-encryption").is_some();
        if same
            && !replace_meta
            && !changes_storage
            && !encrypts
            && versioning == Versioning::Unversioned
        {
            return Err(invalid(
                "InvalidRequest",
                "This copy request is illegal because it is trying to copy an object to itself without changing the object's metadata, storage class, website redirect location or encryption attributes.",
            ));
        }
        let fresh = self.new_meta(ctx, bucket, input);
        let mut meta = if replace_meta {
            fresh.clone()
        } else {
            src.meta.clone()
        };
        meta["Tags"] = if replace_tags {
            fresh["Tags"].clone()
        } else {
            src.meta["Tags"].clone()
        };
        meta["Encryption"] = fresh["Encryption"].clone();
        // Lock, ACL and restore state belong to the source version, not to its copy.
        if let Some(m) = meta.as_object_mut() {
            for field in ["Retention", "LegalHold", "Acl", "Restore"] {
                m.remove(field);
            }
        }
        self.buckets.new_object(ctx, bucket, input, &mut meta)?;
        meta["StorageClass"] = input
            .header("x-amz-storage-class")
            .map(|c| json!(c))
            .unwrap_or_else(|| json!("STANDARD"));
        let obj = NewObject {
            etag: md5_etag(&src.data),
            data: src.data.clone(),
            meta,
            parts: Vec::new(),
            id: None,
        };
        let v = self
            .objects
            .put(
                &ctx.sandbox,
                &self.buckets.key(ctx, bucket)?,
                key,
                obj,
                versioning,
                &Conditions::default(),
            )
            .map_err(object_error)?;
        let mut out = xml_output(200, format!(
            "{XML_DECL}<CopyObjectResult xmlns=\"{NS}\"><LastModified>{}</LastModified><ETag>{}</ETag></CopyObjectResult>",
            iso(v.modified), escape(&v.etag)
        ));
        if let Some(sv) = src_version {
            out.headers
                .push(("x-amz-copy-source-version-id".into(), sv));
        }
        if versioning != Versioning::Unversioned {
            out.headers.push(("x-amz-version-id".into(), v.id));
        }
        out.headers.extend(encryption_headers(&v.meta));
        Ok(out)
    }

    fn delete_objects(
        &self,
        ctx: &RequestContext,
        b: &str,
        input: &OpInput,
        versioning: Versioning,
        changes: &mut Vec<Change>,
    ) -> Result<OpOutput, CloudError> {
        let req = input.body.get("Delete").cloned().unwrap_or(Value::Null);
        let quiet = text(&req["Quiet"]) == "true";
        let objects = list(req.get("Object"));
        if objects.is_empty() || objects.len() > 1000 {
            return Err(invalid(
                "MalformedXML",
                "The XML you provided was not well-formed or did not validate against our published schema",
            ));
        }
        let mut out = String::new();
        for o in objects {
            let key = text(&o["Key"]);
            let vid = o.get("VersionId").map(text).filter(|v| !v.is_empty());
            if let Err(e) = self.unlocked(ctx, b, &key, vid.as_deref(), input) {
                out.push_str(&format!(
                    "<Error><Key>{}</Key><Code>{}</Code><Message>{}</Message></Error>",
                    escape(&key),
                    e.code,
                    escape(&e.message)
                ));
                continue;
            }
            match self
                .objects
                .delete(&ctx.sandbox, b, &key, vid.as_deref(), versioning)
            {
                Ok(d) if quiet => changes.push(Self::removed(&key, &d, vid.is_some())),
                Ok(d) => {
                    changes.push(Self::removed(&key, &d, vid.is_some()));
                    let mut x = format!("<Deleted><Key>{}</Key>", escape(&key));
                    if let Some(v) = &vid {
                        x.push_str(&format!("<VersionId>{}</VersionId>", escape(v)));
                    }
                    if d.delete_marker {
                        x.push_str("<DeleteMarker>true</DeleteMarker>");
                        if let Some(v) = &d.version {
                            x.push_str(&format!(
                                "<DeleteMarkerVersionId>{}</DeleteMarkerVersionId>",
                                escape(v)
                            ));
                        }
                    }
                    x.push_str("</Deleted>");
                    out.push_str(&x);
                }
                Err(e) => {
                    let e = object_error(e);
                    out.push_str(&format!(
                        "<Error><Key>{}</Key><Code>{}</Code><Message>{}</Message></Error>",
                        escape(&key),
                        e.code,
                        escape(&e.message)
                    ));
                }
            }
        }
        Ok(xml_output(
            200,
            format!("{XML_DECL}<DeleteResult xmlns=\"{NS}\">{out}</DeleteResult>"),
        ))
    }

    fn contents(items: &[Listed], enc: &Enc, owner: bool) -> String {
        items
            .iter()
            .map(|i| {
                format!(
                    "<Contents><Key>{}</Key><LastModified>{}</LastModified><ETag>{}</ETag><Size>{}</Size>{}<StorageClass>{}</StorageClass></Contents>",
                    enc.s(&i.key),
                    iso(i.version.modified),
                    escape(&i.version.etag),
                    i.version.size(),
                    if owner { OWNER } else { "" },
                    storage_class(&i.version)
                )
            })
            .collect()
    }

    fn list_objects(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        b: &str,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let enc = Enc::of(input);
        let prefix = input.query("prefix").unwrap_or_default();
        let delimiter = input.query("delimiter").filter(|d| !d.is_empty());
        let max = max_keys(input, "max-keys")?;
        let v2 = op == "ListObjectsV2";
        let token = input.query("continuation-token");
        let token_key = match token {
            Some(t) => Some(String::from_utf8(base64_decode(t)).map_err(|_| {
                invalid(
                    "InvalidArgument",
                    "The continuation token provided is incorrect",
                )
            })?),
            None => None,
        };
        let start_after = input.query("start-after").filter(|s| !s.is_empty());
        let marker = input.query("marker").filter(|s| !s.is_empty());
        let after = if v2 {
            token_key.as_deref().or(start_after)
        } else {
            marker
        };
        let l = if max == 0 {
            Default::default()
        } else {
            self.objects.list(
                &ctx.sandbox,
                b,
                &ListQuery {
                    prefix,
                    delimiter,
                    after,
                    after_version: None,
                    max,
                },
            )
        };
        let contents = Self::contents(
            &l.items,
            &enc,
            !v2 || input.query("fetch-owner") == Some("true"),
        );
        let common = prefixes(&l.prefixes, &enc);
        let head = format!(
            "<Name>{}</Name><Prefix>{}</Prefix>{}<MaxKeys>{max}</MaxKeys>{}<IsTruncated>{}</IsTruncated>",
            escape(bucket),
            enc.s(prefix),
            if v2 {
                format!(
                    "<KeyCount>{}</KeyCount>{}{}",
                    l.items.len() + l.prefixes.len(),
                    opt("ContinuationToken", token, &Enc(false)),
                    opt("StartAfter", start_after, &enc)
                )
            } else {
                format!("<Marker>{}</Marker>", enc.s(marker.unwrap_or_default()))
            },
            opt("Delimiter", delimiter, &enc),
            l.truncated
        );
        let next = match (&l.next, l.truncated) {
            (Some(n), true) if v2 => format!(
                "<NextContinuationToken>{}</NextContinuationToken>",
                base64_encode(n.as_bytes())
            ),
            (Some(n), true) if delimiter.is_some() => {
                format!("<NextMarker>{}</NextMarker>", enc.s(n))
            }
            _ => String::new(),
        };
        Ok(xml_output(
            200,
            format!(
                "{XML_DECL}<ListBucketResult xmlns=\"{NS}\">{head}{next}{contents}{common}{}</ListBucketResult>",
                enc.tag()
            ),
        ))
    }

    fn list_versions(
        &self,
        bucket: &str,
        b: &str,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let enc = Enc::of(input);
        let prefix = input.query("prefix").unwrap_or_default();
        let delimiter = input.query("delimiter").filter(|d| !d.is_empty());
        let max = max_keys(input, "max-keys")?;
        let key_marker = input.query("key-marker").filter(|s| !s.is_empty());
        let version_marker = input.query("version-id-marker").filter(|s| !s.is_empty());
        let l = self.objects.list_versions(
            &ctx.sandbox,
            b,
            &ListQuery {
                prefix,
                delimiter,
                after: key_marker,
                after_version: version_marker,
                max,
            },
        );
        let items: String = l
            .items
            .iter()
            .map(|i| {
                let v = &i.version;
                if v.delete_marker {
                    format!(
                        "<DeleteMarker><Key>{}</Key><VersionId>{}</VersionId><IsLatest>{}</IsLatest><LastModified>{}</LastModified>{OWNER}</DeleteMarker>",
                        enc.s(&i.key), escape(&v.id), i.latest, iso(v.modified)
                    )
                } else {
                    format!(
                        "<Version><Key>{}</Key><VersionId>{}</VersionId><IsLatest>{}</IsLatest><LastModified>{}</LastModified><ETag>{}</ETag><Size>{}</Size>{OWNER}<StorageClass>{}</StorageClass></Version>",
                        enc.s(&i.key), escape(&v.id), i.latest, iso(v.modified), escape(&v.etag), v.size(), storage_class(v)
                    )
                }
            })
            .collect();
        let next = if l.truncated {
            format!(
                "{}{}",
                opt("NextKeyMarker", l.next.as_deref(), &enc),
                opt(
                    "NextVersionIdMarker",
                    l.next_version.as_deref(),
                    &Enc(false)
                )
            )
        } else {
            String::new()
        };
        Ok(xml_output(200, format!(
            "{XML_DECL}<ListVersionsResult xmlns=\"{NS}\"><Name>{}</Name><Prefix>{}</Prefix><KeyMarker>{}</KeyMarker><VersionIdMarker>{}</VersionIdMarker>{next}<MaxKeys>{max}</MaxKeys>{}<IsTruncated>{}</IsTruncated>{items}{}{}</ListVersionsResult>",
            escape(bucket), enc.s(prefix), enc.s(key_marker.unwrap_or_default()), escape(version_marker.unwrap_or_default()),
            opt("Delimiter", delimiter, &enc), l.truncated, prefixes(&l.prefixes, &enc), enc.tag()
        )))
    }
}

fn delete_headers(mut out: OpOutput, d: &Deleted) -> OpOutput {
    if d.delete_marker {
        out.headers
            .push(("x-amz-delete-marker".into(), "true".into()));
    }
    if let Some(v) = &d.version {
        out.headers.push(("x-amz-version-id".into(), v.clone()));
    }
    out
}

fn base64_encode(b: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b)
}

fn base64_decode(s: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .unwrap_or_default()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn multipart_etag_matches_s3() {
        let p = |etag: &str| Part {
            number: 1,
            etag: etag.into(),
            data: Vec::new(),
            modified: OffsetDateTime::UNIX_EPOCH,
        };
        let a = p(&md5_etag(b"hello"));
        let b = p(&md5_etag(b"world"));
        // md5(md5("hello") || md5("world")), as `aws s3` computes it.
        let joined: Vec<u8> = [
            hex_bytes(&md5::hex(b"hello")),
            hex_bytes(&md5::hex(b"world")),
        ]
        .concat();
        assert_eq!(
            multipart_etag(&[&a, &b]),
            format!("\"{}-2\"", md5::hex(&joined))
        );
    }

    #[test]
    fn http_dates_round_trip() {
        let t = parse_http_date("Wed, 01 Jan 2025 00:00:00 GMT").unwrap();
        assert_eq!(http_date(t), "Wed, 01 Jan 2025 00:00:00 GMT");
        assert_eq!(iso(t), "2025-01-01T00:00:00.000Z");
    }
}
