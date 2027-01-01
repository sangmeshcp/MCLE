//! What a request names besides a bucket (an access point), and the further permissions object
//! lock asks for.

use crate::{record_id, scope, S3};
use mcle_cloud_aws::targets::{self, Call};
use mcle_s3::{err, points::Via, protect};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::util::{percent_decode, percent_encode};
use mcle_sdk::{CloudError, OpInput, RequestContext, Scope};
use serde_json::{json, Value};

/// Bucket operations an access point also answers; object operations always do.
const ON_POINT: [&str; 7] = [
    "ListObjects",
    "ListObjectsV2",
    "ListObjectVersions",
    "ListMultipartUploads",
    "DeleteObjects",
    "HeadBucket",
    "GetBucketLocation",
];

fn denied() -> CloudError {
    err(ErrorKind::AccessDenied, "AccessDenied", "Access Denied").with_status(403)
}

impl S3 {
    /// The access point `name` stands for, unless a bucket has that name.
    fn point(&self, ctx: &RequestContext, name: &str) -> Option<Via> {
        let bucket = self
            .generic
            .engine()
            .get(&ctx.sandbox, "bucket", &record_id(ctx, name));
        if name.is_empty() || bucket.is_some() {
            return None;
        }
        let (account, region) = scope(ctx);
        self.buckets
            .points
            .resolve(&ctx.sandbox, &account, &region, name)
    }

    /// Rewrites a request made through an access point into one on its bucket.
    pub(crate) fn through_access_point(
        &self,
        ctx: &RequestContext,
        op: &str,
        mut input: OpInput,
    ) -> Result<(RequestContext, OpInput), CloudError> {
        let mut ctx = ctx.clone();
        if op == "CreateBucket" {
            return Ok((ctx, input));
        }
        let usable = |via: &Via| match via.record["NetworkOrigin"] == "VPC" {
            // No request to MCLE comes from inside a VPC.
            true => Err(denied()),
            false => Ok(()),
        };
        if let Some(header) = input.header("x-amz-copy-source").map(str::to_string) {
            let (path, query) = header.split_once('?').unwrap_or((&header, ""));
            let path = percent_decode(path);
            let path = path.trim_start_matches('/');
            let split = match path.starts_with("arn:") {
                true => path.split_once("/object/"),
                false => path.split_once('/'),
            };
            if let Some((name, key)) = split {
                if let Some(via) = self.point(&ctx, name) {
                    usable(&via)?;
                    let mut source =
                        format!("{}/{}", via.bucket, percent_encode(key).replace("%2F", "/"));
                    if !query.is_empty() {
                        source = format!("{source}?{query}");
                    }
                    for (k, v) in &mut input.headers {
                        if k == "x-amz-copy-source" {
                            v.clone_from(&source);
                        }
                    }
                }
            }
        }
        let name = input.param("Bucket").unwrap_or_default().to_string();
        let Some(via) = self.point(&ctx, &name) else {
            return Ok((ctx, input));
        };
        usable(&via)?;
        if input.param("Key").is_none() && !ON_POINT.contains(&op) {
            return Err(err(
                ErrorKind::InvalidArgument,
                "MethodNotAllowed",
                "The specified method is not allowed against this resource.",
            )
            .with_status(405));
        }
        for (k, v) in &mut input.path_params {
            if k == "Bucket" {
                v.clone_from(&via.bucket);
            }
        }
        if let Scope::Aws { region, .. } = &mut ctx.scope {
            *region = via.region;
        }
        Ok((ctx, input))
    }

    /// Whether the caller may do what the internal operation `op` stands for on the object.
    async fn permitted(&self, ctx: &RequestContext, op: &str, bucket: &str, key: &str) -> bool {
        let (account, region) = scope(ctx);
        let arn = format!("arn:aws:s3:{region}:{account}:{bucket}");
        let mut call = Call::new("s3", op, json!({"Bucket": bucket, "Key": key}));
        call.path.push(("Bucket".into(), bucket.into()));
        let who = targets::As {
            sandbox: &ctx.sandbox,
            principal: ctx.principal.clone(),
            origin: targets::resource_id(&arn),
            depth: 1,
        };
        targets::invoke(&self.buckets.host, who, &arn, call)
            .await
            .is_ok()
    }

    /// Writing lock settings with an object needs their permissions, and bypassing governance
    /// retention needs `s3:BypassGovernanceRetention`: without it the request is judged as if it
    /// had not asked.
    pub(crate) async fn check_lock_permissions(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &mut OpInput,
    ) -> Result<(), CloudError> {
        let bucket = input.param("Bucket").unwrap_or_default().to_string();
        let key = input.param("Key").unwrap_or_default().to_string();
        if matches!(op, "PutObject" | "CopyObject" | "CreateMultipartUpload") {
            for (header, check) in [
                ("x-amz-object-lock-mode", "CheckPutObjectRetention"),
                ("x-amz-object-lock-legal-hold", "CheckPutObjectLegalHold"),
            ] {
                if input.header(header).is_some()
                    && !self.permitted(ctx, check, &bucket, &key).await
                {
                    return Err(denied());
                }
            }
        }
        if !protect::bypasses(input) {
            return Ok(());
        }
        let keys: Vec<String> = match op {
            "DeleteObjects" => match input.body.pointer("/Delete/Object") {
                Some(Value::Array(a)) => a.iter().collect(),
                Some(one) => vec![one],
                None => Vec::new(),
            }
            .into_iter()
            .filter_map(|o| o["Key"].as_str().map(str::to_string))
            .collect(),
            "DeleteObject" | "PutObjectRetention" => vec![key],
            _ => return Ok(()),
        };
        for key in keys {
            if !self
                .permitted(ctx, "CheckBypassGovernance", &bucket, &key)
                .await
            {
                input.headers.retain(|(k, _)| k != protect::BYPASS_HEADER);
                break;
            }
        }
        Ok(())
    }
}
