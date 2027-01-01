//! Object ACLs, object lock, attributes, restore and rename.

use crate::{acl, S3Buckets};
use mcle_engine_object::{ObjectError, Version, Versioning};
use mcle_s3::{err, escape, protect, xml_output, Buckets, S3Objects, NS};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::util::percent_decode;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime, Time};

const DECL: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n";

fn invalid(code: &str, msg: impl AsRef<str>) -> CloudError {
    err(ErrorKind::InvalidArgument, code, msg.as_ref()).with_status(400)
}

fn missing_key() -> CloudError {
    err(
        ErrorKind::NotFound,
        "NoSuchKey",
        "The specified key does not exist.",
    )
    .with_status(404)
}

fn store_error(e: ObjectError) -> CloudError {
    match e {
        ObjectError::NoSuchVersion => err(
            ErrorKind::NotFound,
            "NoSuchVersion",
            "The specified version does not exist.",
        )
        .with_status(404),
        ObjectError::DeleteMarker(_) => err(
            ErrorKind::InvalidArgument,
            "MethodNotAllowed",
            "The specified method is not allowed against this resource.",
        )
        .with_status(405),
        ObjectError::Store(m) => CloudError::internal(m),
        _ => missing_key(),
    }
}

fn no_lock_configuration() -> CloudError {
    err(
        ErrorKind::NotFound,
        "NoSuchObjectLockConfiguration",
        "The specified object does not have a ObjectLock configuration",
    )
    .with_status(404)
}

fn bucket_unlocked() -> CloudError {
    invalid(
        "InvalidRequest",
        "Bucket is missing Object Lock Configuration",
    )
}

fn iso(t: OffsetDateTime) -> String {
    let t = t.replace_nanosecond(0).unwrap_or(t);
    t.format(&Rfc3339).unwrap_or_default()
}

fn retention_of(mode: &str, until: &str, now: OffsetDateTime) -> Result<Value, CloudError> {
    if !matches!(mode, "GOVERNANCE" | "COMPLIANCE") {
        return Err(invalid("InvalidArgument", "Unknown wormMode directive."));
    }
    let until = protect::time(until)
        .ok_or_else(|| invalid("InvalidArgument", "The retain until date is not a date"))?;
    if until <= now {
        return Err(invalid(
            "InvalidArgument",
            "The retain until date must be in the future!",
        ));
    }
    Ok(json!({"Mode": mode, "RetainUntilDate": iso(until)}))
}

impl S3Buckets {
    /// The bucket's object lock configuration, when object lock is enabled.
    pub(crate) fn object_lock(&self, ctx: &RequestContext, bucket: &str) -> Option<Value> {
        let stored = self.field(ctx, bucket, "ObjectLockConfiguration")?;
        let config = stored
            .get("ObjectLockConfiguration")
            .cloned()
            .unwrap_or(stored);
        (config["ObjectLockEnabled"] == "Enabled").then_some(config)
    }

    fn acls_disabled(&self, ctx: &RequestContext, bucket: &str) -> bool {
        self.field(ctx, bucket, "OwnershipControls")
            .is_some_and(|c| c.to_string().contains("BucketOwnerEnforced"))
    }

    /// The ACL a request sets on an object, if it names one.
    fn requested_acl(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        input: &OpInput,
        body: Option<&Value>,
    ) -> Result<Option<Value>, CloudError> {
        let canned = input.header("x-amz-acl");
        let grants = input
            .headers
            .iter()
            .any(|(k, _)| k.starts_with("x-amz-grant-"));
        if canned.is_none() && !grants && body.is_none() {
            return Ok(None);
        }
        if let Some(name) = canned {
            const CANNED: [&str; 7] = [
                "private",
                "public-read",
                "public-read-write",
                "authenticated-read",
                "aws-exec-read",
                "bucket-owner-read",
                "bucket-owner-full-control",
            ];
            if !CANNED.contains(&name) {
                return Err(invalid("InvalidArgument", "Invalid canned ACL"));
            }
        }
        // The one ACL a bucket with ACLs disabled still accepts changes nothing.
        if self.acls_disabled(ctx, bucket) && canned != Some("bucket-owner-full-control") {
            return Err(invalid(
                "AccessControlListNotSupported",
                "The bucket does not allow ACLs",
            ));
        }
        Ok(Some(acl::policy(input, body)))
    }

    pub(crate) fn apply_to_new(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        input: &OpInput,
        meta: &mut Value,
    ) -> Result<(), CloudError> {
        if let Some(policy) = self.requested_acl(ctx, bucket, input, None)? {
            meta["Acl"] = policy;
        }
        let mode = input.header("x-amz-object-lock-mode");
        let until = input.header("x-amz-object-lock-retain-until-date");
        let hold = input.header("x-amz-object-lock-legal-hold");
        let lock = self.object_lock(ctx, bucket);
        if lock.is_none() && (mode.is_some() || until.is_some() || hold.is_some()) {
            return Err(bucket_unlocked());
        }
        match (mode, until) {
            (Some(mode), Some(until)) => {
                meta["Retention"] = retention_of(mode, until, self.host.clock.now())?;
            }
            (None, None) => {
                let default = lock
                    .as_ref()
                    .map(|c| c["Rule"]["DefaultRetention"].clone())
                    .unwrap_or_default();
                let number = |v: &Value| match v {
                    Value::String(s) => s.parse::<i64>().ok(),
                    v => v.as_i64(),
                };
                let days = number(&default["Days"])
                    .or_else(|| number(&default["Years"]).map(|y| y * 365));
                if let (Some(mode), Some(days)) = (default["Mode"].as_str(), days) {
                    let until = self.host.clock.now() + Duration::days(days);
                    meta["Retention"] = json!({"Mode": mode, "RetainUntilDate": iso(until)});
                }
            }
            _ => {
                return Err(invalid(
                    "InvalidArgument",
                    "x-amz-object-lock-retain-until-date and x-amz-object-lock-mode must both be supplied",
                ))
            }
        }
        match hold {
            Some(status @ ("ON" | "OFF")) => meta["LegalHold"] = json!(status),
            Some(_) => {
                return Err(invalid(
                    "InvalidArgument",
                    "Legal Hold must be either ON or OFF",
                ))
            }
            None => {}
        }
        Ok(())
    }
}

const OPS: [&str; 9] = [
    "GetObjectAcl",
    "PutObjectAcl",
    "GetObjectRetention",
    "PutObjectRetention",
    "GetObjectLegalHold",
    "PutObjectLegalHold",
    "GetObjectAttributes",
    "RestoreObject",
    "RenameObject",
];

pub fn handles(op: &str) -> bool {
    OPS.contains(&op)
}

struct Target<'a> {
    ctx: &'a RequestContext,
    objects: &'a S3Objects,
    key: String,
    bucket_key: String,
    object: &'a str,
    version_id: Option<&'a str>,
    versioning: Versioning,
}

impl Target<'_> {
    fn version(&self) -> Result<Version, CloudError> {
        self.objects
            .engine()
            .get(
                &self.ctx.sandbox,
                &self.bucket_key,
                self.object,
                self.version_id,
            )
            .map_err(store_error)
    }

    fn update(&self, change: impl FnOnce(&mut Value)) -> Result<Version, CloudError> {
        self.objects
            .engine()
            .update_meta(
                &self.ctx.sandbox,
                &self.bucket_key,
                self.object,
                self.version_id,
                change,
            )
            .map_err(store_error)
    }

    fn versioned(&self, mut out: OpOutput, v: &Version) -> OpOutput {
        if self.versioning != Versioning::Unversioned {
            out.headers.push(("x-amz-version-id".into(), v.id.clone()));
        }
        out
    }
}

fn document(body: String) -> OpOutput {
    xml_output(200, format!("{DECL}{body}"))
}

fn acl_xml(policy: &Value) -> String {
    let field = |v: &Value, name: &str| {
        v[name]
            .as_str()
            .map(|s| format!("<{name}>{}</{name}>", escape(s)))
            .unwrap_or_default()
    };
    let grants: String = policy["AccessControlList"]["Grant"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|g| {
            let who = &g["Grantee"];
            let members: String = ["ID", "DisplayName", "URI", "EmailAddress"]
                .iter()
                .map(|n| field(who, n))
                .collect();
            format!(
                "<Grant><Grantee xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:type=\"{}\">{members}</Grantee>{}</Grant>",
                escape(who["@xsi:type"].as_str().unwrap_or("CanonicalUser")),
                field(g, "Permission")
            )
        })
        .collect();
    format!(
        "<AccessControlPolicy xmlns=\"{NS}\"><Owner>{}{}</Owner><AccessControlList>{grants}</AccessControlList></AccessControlPolicy>",
        field(&policy["Owner"], "ID"),
        field(&policy["Owner"], "DisplayName")
    )
}

pub(crate) fn serve(
    ctx: &RequestContext,
    buckets: &S3Buckets,
    objects: &S3Objects,
    op: &str,
    input: &OpInput,
) -> Result<OpOutput, CloudError> {
    let bucket = input.param("Bucket").unwrap_or_default();
    let bucket_key = buckets.key(ctx, bucket)?;
    let object = input.param("Key").unwrap_or_default();
    let t = Target {
        ctx,
        objects,
        key: object.to_string(),
        bucket_key,
        object,
        version_id: input.query("versionId").filter(|v| !v.is_empty()),
        versioning: buckets.versioning(ctx, bucket),
    };
    let now = buckets.host.clock.now();
    match op {
        "GetObjectAcl" => {
            let v = t.version()?;
            let mut policy = v.meta["Acl"].clone();
            if policy["AccessControlList"]["Grant"]
                .as_array()
                .is_none_or(Vec::is_empty)
            {
                let mut private = OpInput::default();
                private.headers.push(("x-amz-acl".into(), "private".into()));
                policy = acl::policy(&private, None);
            }
            Ok(t.versioned(document(acl_xml(&policy)), &v))
        }
        "PutObjectAcl" => {
            let body = input.body.get("AccessControlPolicy").unwrap_or(&input.body);
            let body = body.get("AccessControlList").is_some().then_some(body);
            let policy = buckets
                .requested_acl(ctx, bucket, input, body)?
                .ok_or_else(|| {
                    invalid(
                        "MissingSecurityHeader",
                        "Your request was missing a required header",
                    )
                })?;
            let v = t.update(|m| m["Acl"] = policy)?;
            Ok(t.versioned(OpOutput::empty(200), &v))
        }
        "GetObjectRetention" => {
            buckets
                .object_lock(ctx, bucket)
                .ok_or_else(bucket_unlocked)?;
            let v = t.version()?;
            let r = &v.meta["Retention"];
            let (Some(mode), Some(until)) = (r["Mode"].as_str(), r["RetainUntilDate"].as_str())
            else {
                return Err(no_lock_configuration());
            };
            Ok(document(format!(
                "<Retention xmlns=\"{NS}\"><Mode>{mode}</Mode><RetainUntilDate>{until}</RetainUntilDate></Retention>"
            )))
        }
        "PutObjectRetention" => {
            buckets
                .object_lock(ctx, bucket)
                .ok_or_else(bucket_unlocked)?;
            let body = input.body.get("Retention").unwrap_or(&input.body);
            let mode = body["Mode"].as_str();
            let until = body["RetainUntilDate"].as_str();
            let next = match (mode, until) {
                (Some(mode), Some(until)) => Some(retention_of(mode, until, now)?),
                (None, None) => None,
                _ => {
                    return Err(invalid(
                        "MalformedXML",
                        "The XML you provided was not well-formed or did not validate against our published schema",
                    ))
                }
            };
            let held = t.version()?.meta["Retention"].clone();
            let current = held["RetainUntilDate"]
                .as_str()
                .and_then(protect::time)
                .filter(|u| *u > now);
            if let Some(current) = current {
                // Lengthening in the same or a stricter mode is always allowed.
                let stays = next.as_ref().is_some_and(|n| {
                    n["RetainUntilDate"]
                        .as_str()
                        .and_then(protect::time)
                        .is_some_and(|u| u >= current)
                        && (n["Mode"] == held["Mode"] || n["Mode"] == "COMPLIANCE")
                });
                let bypass = held["Mode"] == "GOVERNANCE" && protect::bypasses(input);
                if !stays && !bypass {
                    return Err(protect::locked_error());
                }
            }
            let v = t.update(|m| match next {
                Some(next) => m["Retention"] = next,
                None => {
                    if let Some(m) = m.as_object_mut() {
                        m.remove("Retention");
                    }
                }
            })?;
            Ok(t.versioned(OpOutput::empty(200), &v))
        }
        "GetObjectLegalHold" => {
            buckets
                .object_lock(ctx, bucket)
                .ok_or_else(bucket_unlocked)?;
            let v = t.version()?;
            let status = v.meta["LegalHold"]
                .as_str()
                .ok_or_else(no_lock_configuration)?;
            Ok(document(format!(
                "<LegalHold xmlns=\"{NS}\"><Status>{status}</Status></LegalHold>"
            )))
        }
        "PutObjectLegalHold" => {
            buckets
                .object_lock(ctx, bucket)
                .ok_or_else(bucket_unlocked)?;
            let body = input.body.get("LegalHold").unwrap_or(&input.body);
            let Some(status @ ("ON" | "OFF")) = body["Status"].as_str() else {
                return Err(invalid(
                    "MalformedXML",
                    "Legal Hold must be either ON or OFF",
                ));
            };
            let v = t.update(|m| m["LegalHold"] = json!(status))?;
            Ok(t.versioned(OpOutput::empty(200), &v))
        }
        "GetObjectAttributes" => attributes(&t, input),
        "RestoreObject" => restore(&t, input, now),
        "RenameObject" => rename(&t, buckets, bucket, input),
        _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
    }
}

fn attributes(t: &Target, input: &OpInput) -> Result<OpOutput, CloudError> {
    const KNOWN: [&str; 5] = [
        "ETag",
        "Checksum",
        "ObjectParts",
        "StorageClass",
        "ObjectSize",
    ];
    let wanted: Vec<&str> = input
        .headers
        .iter()
        .filter(|(k, _)| k == "x-amz-object-attributes")
        .flat_map(|(_, v)| v.split(',').map(str::trim))
        .collect();
    if wanted.is_empty() || wanted.iter().any(|w| !KNOWN.contains(w)) {
        return Err(invalid(
            "InvalidArgument",
            "Invalid attribute name specified.",
        ));
    }
    let v = t.version()?;
    let mut x = String::new();
    if wanted.contains(&"ETag") {
        x.push_str(&format!(
            "<ETag>{}</ETag>",
            escape(v.etag.trim_matches('"'))
        ));
    }
    if wanted.contains(&"ObjectParts") && !v.parts.is_empty() {
        let number = |name: &str| input.header(name).and_then(|n| n.parse::<usize>().ok());
        let max = number("x-amz-max-parts").unwrap_or(1000).min(1000);
        let marker = number("x-amz-part-number-marker").unwrap_or(0);
        let page: Vec<(usize, u64)> = v
            .parts
            .iter()
            .enumerate()
            .map(|(i, size)| (i + 1, *size))
            .skip(marker)
            .take(max)
            .collect();
        let next = page.last().map_or(marker, |p| p.0);
        let parts: String = page
            .iter()
            .map(|(n, size)| {
                format!("<Part><PartNumber>{n}</PartNumber><Size>{size}</Size></Part>")
            })
            .collect();
        x.push_str(&format!(
            "<ObjectParts><PartsCount>{}</PartsCount><PartNumberMarker>{marker}</PartNumberMarker><NextPartNumberMarker>{next}</NextPartNumberMarker><MaxParts>{max}</MaxParts><IsTruncated>{}</IsTruncated>{parts}</ObjectParts>",
            v.parts.len(),
            next < v.parts.len()
        ));
    }
    if wanted.contains(&"StorageClass") {
        let class = v.meta["StorageClass"].as_str().unwrap_or("STANDARD");
        x.push_str(&format!("<StorageClass>{}</StorageClass>", escape(class)));
    }
    if wanted.contains(&"ObjectSize") {
        x.push_str(&format!("<ObjectSize>{}</ObjectSize>", v.size()));
    }
    let mut out = document(format!(
        "<GetObjectAttributesResponse xmlns=\"{NS}\">{x}</GetObjectAttributesResponse>"
    ));
    let modified = v
        .modified
        .format(&time::format_description::well_known::Rfc2822)
        .unwrap_or_default()
        .replace("+0000", "GMT");
    out.headers.push(("last-modified".into(), modified));
    Ok(t.versioned(out, &v))
}

/// Restores complete at once; the copy lasts until the midnight after `Days` days.
fn restore(t: &Target, input: &OpInput, now: OffsetDateTime) -> Result<OpOutput, CloudError> {
    let request = input.body.get("RestoreRequest").unwrap_or(&input.body);
    if request.get("Type").is_some() || request.get("OutputLocation").is_some() {
        return Err(invalid(
            "NotImplemented",
            "MCLE does not run select restores",
        ));
    }
    let v = t.version()?;
    let class = v.meta["StorageClass"].as_str().unwrap_or("STANDARD");
    if !protect::is_archive_class(class) {
        return Err(err(
            ErrorKind::InvalidArgument,
            "InvalidObjectState",
            "Restore is not allowed for the object's current storage class",
        )
        .with_status(403));
    }
    let days = match &request["Days"] {
        Value::String(s) => s.parse::<i64>().ok(),
        v => v.as_i64(),
    };
    let days = days
        .filter(|d| (1..=36500).contains(d))
        .ok_or_else(|| invalid("InvalidArgument", "Days must be a positive integer"))?;
    let restored = !protect::cold(&v, now);
    let expiry = (now + Duration::days(days + 1)).replace_time(Time::MIDNIGHT);
    let v = t.update(|m| m["Restore"] = json!(iso(expiry)))?;
    Ok(t.versioned(OpOutput::empty(if restored { 200 } else { 202 }), &v))
}

/// Only directory buckets rename, and they are unversioned.
fn rename(
    t: &Target,
    buckets: &S3Buckets,
    bucket: &str,
    input: &OpInput,
) -> Result<OpOutput, CloudError> {
    if !bucket.ends_with("--x-s3") {
        return Err(invalid(
            "InvalidRequest",
            "RenameObject is only supported for directory buckets",
        ));
    }
    let source = percent_decode(input.header("x-amz-rename-source").unwrap_or_default());
    let source = source
        .trim_start_matches('/')
        .strip_prefix(&format!("{bucket}/"))
        .unwrap_or(source.trim_start_matches('/'));
    if source.is_empty() || source == t.key || source.ends_with('/') || t.key.ends_with('/') {
        return Err(invalid(
            "InvalidRequest",
            "The source and destination of a rename must be two different object keys",
        ));
    }
    let sb = &t.ctx.sandbox;
    let engine = t.objects.engine();
    let from = engine
        .get(sb, &t.bucket_key, source, None)
        .map_err(store_error)?;
    let conditions = |prefix: &str| {
        let header = |name: &str| input.header(&format!("{prefix}{name}")).map(str::to_string);
        let date = |name: &str| {
            header(name).and_then(|d| {
                OffsetDateTime::parse(
                    &d.replace("GMT", "+0000"),
                    &time::format_description::well_known::Rfc2822,
                )
                .ok()
            })
        };
        mcle_engine_object::Conditions {
            if_match: header("if-match"),
            if_none_match: header("if-none-match"),
            if_modified_since: date("if-modified-since"),
            if_unmodified_since: date("if-unmodified-since"),
        }
    };
    let precondition = || {
        err(
            ErrorKind::InvalidArgument,
            "PreconditionFailed",
            "At least one of the pre-conditions you specified did not hold",
        )
        .with_status(412)
    };
    conditions("x-amz-rename-source-")
        .check(Some(&from), false)
        .map_err(|_| precondition())?;
    let object = mcle_engine_object::NewObject {
        data: from.data.clone(),
        etag: from.etag.clone(),
        meta: from.meta.clone(),
        parts: from.parts.clone(),
        id: None,
    };
    engine
        .put(
            sb,
            &t.bucket_key,
            t.object,
            object,
            Versioning::Unversioned,
            &conditions(""),
        )
        .map_err(|e| match e {
            ObjectError::Precondition(_) => precondition(),
            e => store_error(e),
        })?;
    engine
        .delete(sb, &t.bucket_key, source, None, Versioning::Unversioned)
        .map_err(store_error)?;
    buckets.changed(
        t.ctx,
        bucket,
        vec![mcle_s3::Change {
            event: "ObjectRemoved:Delete",
            key: source.to_string(),
            version: None,
            size: None,
            etag: None,
        }],
    );
    Ok(OpOutput::empty(200))
}
