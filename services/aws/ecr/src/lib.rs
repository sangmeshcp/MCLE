#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod registry;

use base64::Engine as _;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_registry::{Image, RegistryEngine, RegistryError};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::OffsetDateTime;

/// Repository records are generic CRUD; images live in the registry engine under the
/// repository name, where `docker push` to the local registry puts them.
pub struct Ecr {
    generic: GenericCrudFacade,
    images: RegistryEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Ecr {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        images: RegistryEngine::new(host),
        host: host.clone(),
    })
}

const PART: u64 = 10 * 1024 * 1024;

fn err(kind: ErrorKind, code: &str, msg: &str) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

fn invalid(msg: &str) -> CloudError {
    err(ErrorKind::InvalidArgument, "InvalidParameterException", msg)
}

fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn secs(t: OffsetDateTime) -> f64 {
    t.unix_timestamp_nanos() as f64 / 1e9
}

fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn image_failure(id: &Value, code: &str, reason: &str) -> Value {
    json!({"imageId": id, "failureCode": code, "failureReason": reason})
}

impl Ecr {
    fn registry(ctx: &RequestContext, body: &Value) -> String {
        text(body, "registryId")
            .map(str::to_string)
            .unwrap_or_else(|| scope(ctx).0)
    }

    /// The repository's name, after checking its record exists.
    fn immutable(&self, ctx: &RequestContext, repo: &str) -> bool {
        let (account, region) = scope(ctx);
        self.generic
            .engine()
            .get(
                &ctx.sandbox,
                "repository",
                &format!("{account}/{region}/{repo}"),
            )
            .is_some_and(|r| r.body["imageTagMutability"] == "IMMUTABLE")
    }

    fn repo(&self, ctx: &RequestContext, body: &Value) -> Result<String, CloudError> {
        let name =
            text(body, "repositoryName").ok_or_else(|| invalid("repositoryName is required"))?;
        let (account, region) = scope(ctx);
        let id = format!("{account}/{region}/{name}");
        if self
            .generic
            .engine()
            .get(&ctx.sandbox, "repository", &id)
            .is_none()
        {
            return Err(err(
                ErrorKind::NotFound,
                "RepositoryNotFoundException",
                &format!(
                    "The repository with name '{name}' does not exist in the registry with id '{account}'"
                ),
            ));
        }
        if !self.images.repository_exists(&ctx.sandbox, name) {
            self.images
                .create_repository(&ctx.sandbox, name)
                .map_err(|e| invalid(&e.message()))?;
        }
        Ok(name.to_string())
    }

    fn uri(&self, ctx: &RequestContext, name: &str) -> String {
        let (account, region) = scope(ctx);
        match mcle_engine_registry::endpoint() {
            Some(e) => format!("{e}/{name}"),
            None => format!("{account}.dkr.ecr.{region}.amazonaws.com/{name}"),
        }
    }

    /// `DescribeRepositories` with `repositoryNames`: those repositories, or an error naming
    /// the first that does not exist.
    async fn describe_named(
        &self,
        ctx: &RequestContext,
        meta: &'static OpMeta,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let names: Vec<String> = input.body["repositoryNames"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .filter(|a: &Vec<String>| !a.is_empty() && a.len() <= 100)
            .ok_or_else(|| invalid("repositoryNames must list 1 to 100 names"))?;
        if !input.body["maxResults"].is_null() || !input.body["nextToken"].is_null() {
            return Err(invalid(
                "repositoryNames cannot be used with maxResults or nextToken",
            ));
        }
        for name in &names {
            self.repo(ctx, &json!({ "repositoryName": name }))?;
        }
        let mut found = Vec::new();
        let mut token = Value::Null;
        loop {
            let mut page = input.clone();
            page.body = json!({});
            if !token.is_null() {
                page.body["nextToken"] = token;
            }
            let out = self.generic.serve_now(ctx, meta, page)?;
            let mcle_sdk::io::Body::Json(v) = out.body else {
                break;
            };
            found.extend(
                v["repositories"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|r| names.iter().any(|n| r["repositoryName"] == n.as_str()))
                    .cloned(),
            );
            token = v["nextToken"].clone();
            if token.is_null() {
                break;
            }
        }
        Ok(OpOutput::json(json!({ "repositories": found })))
    }

    /// The image an `imageId` (`imageDigest` and/or `imageTag`) names.
    fn find<'a>(images: &'a [Image], id: &Value) -> Option<&'a Image> {
        let digest = text(id, "imageDigest");
        let tag = text(id, "imageTag");
        images.iter().find(|i| {
            digest.is_none_or(|d| i.digest == d)
                && tag.is_none_or(|t| i.tags.iter().any(|x| x == t))
                && (digest.is_some() || tag.is_some())
        })
    }

    fn detail(registry: &str, repo: &str, i: &Image) -> Value {
        let mut d = json!({
            "registryId": registry,
            "repositoryName": repo,
            "imageDigest": i.digest,
            "imageSizeInBytes": i.size,
            "imagePushedAt": secs(i.pushed),
            "imageManifestMediaType": i.media_type,
        });
        if !i.tags.is_empty() {
            d["imageTags"] = json!(i.tags);
        }
        if let Some(a) = &i.artifact_type {
            d["artifactMediaType"] = json!(a);
        }
        d
    }

    fn images_op(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let registry = Self::registry(ctx, b);
        match op {
            "GetAuthorizationToken" => {
                let key = ctx
                    .principal
                    .access_key
                    .clone()
                    .unwrap_or_else(|| "mcle".into());
                let token = token(&key);
                let endpoint = mcle_engine_registry::endpoint()
                    .map(|e| format!("http://{e}"))
                    .unwrap_or_else(|| ctx.public_base_url.clone());
                let expires = self.host.clock.now() + time::Duration::hours(12);
                Ok(json!({"authorizationData": [{
                    "authorizationToken": token,
                    "expiresAt": secs(expires),
                    "proxyEndpoint": endpoint,
                }]}))
            }
            "DescribeImages" => {
                let repo = self.repo(ctx, b)?;
                let all = self.images.images(sb, &repo).map_err(reg)?;
                let tag_status = b
                    .pointer("/filter/tagStatus")
                    .and_then(Value::as_str)
                    .unwrap_or("ANY");
                let picked: Vec<&Image> = match b.get("imageIds").and_then(Value::as_array) {
                    Some(ids) => {
                        let mut out = Vec::new();
                        for id in ids {
                            match Self::find(&all, id) {
                                Some(i) => out.push(i),
                                None => {
                                    return Err(err(
                                        ErrorKind::NotFound,
                                        "ImageNotFoundException",
                                        &format!(
                                            "The image with imageId {id} does not exist within the repository with name '{repo}' in the registry with id '{registry}'"
                                        ),
                                    ))
                                }
                            }
                        }
                        out
                    }
                    None => all
                        .iter()
                        .filter(|i| match tag_status {
                            "TAGGED" => !i.tags.is_empty(),
                            "UNTAGGED" => i.tags.is_empty(),
                            _ => true,
                        })
                        .collect(),
                };
                let details: Vec<Value> = picked
                    .into_iter()
                    .map(|i| Self::detail(&registry, &repo, i))
                    .collect();
                Ok(json!({"imageDetails": details}))
            }
            "ListImages" => {
                let repo = self.repo(ctx, b)?;
                let tag_status = b
                    .pointer("/filter/tagStatus")
                    .and_then(Value::as_str)
                    .unwrap_or("ANY");
                let mut ids = Vec::new();
                for i in self.images.images(sb, &repo).map_err(reg)? {
                    if i.tags.is_empty() {
                        if tag_status != "TAGGED" {
                            ids.push(json!({"imageDigest": i.digest}));
                        }
                    } else if tag_status != "UNTAGGED" {
                        for t in &i.tags {
                            ids.push(json!({"imageDigest": i.digest, "imageTag": t}));
                        }
                    }
                }
                Ok(json!({"imageIds": ids}))
            }
            "BatchGetImage" => {
                let repo = self.repo(ctx, b)?;
                let all = self.images.images(sb, &repo).map_err(reg)?;
                let (mut images, mut failures) = (Vec::new(), Vec::new());
                for id in b
                    .get("imageIds")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    match Self::find(&all, id) {
                        Some(i) => {
                            let (_, m) = self.images.manifest(sb, &repo, &i.digest).map_err(reg)?;
                            let mut image_id = json!({"imageDigest": i.digest});
                            if let Some(t) = text(id, "imageTag") {
                                image_id["imageTag"] = json!(t);
                            }
                            images.push(json!({
                                "registryId": registry,
                                "repositoryName": repo,
                                "imageId": image_id,
                                "imageManifest": String::from_utf8_lossy(&m.data),
                                "imageManifestMediaType": m.media_type,
                            }));
                        }
                        None => failures.push(image_failure(
                            id,
                            "ImageNotFound",
                            "Requested image not found",
                        )),
                    }
                }
                Ok(json!({"images": images, "failures": failures}))
            }
            "BatchDeleteImage" => {
                let repo = self.repo(ctx, b)?;
                let all = self.images.images(sb, &repo).map_err(reg)?;
                let (mut deleted, mut failures) = (Vec::new(), Vec::new());
                for id in b
                    .get("imageIds")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(i) = Self::find(&all, id) else {
                        failures.push(image_failure(
                            id,
                            "ImageNotFound",
                            "Requested image not found",
                        ));
                        continue;
                    };
                    // A tag alone removes the tag; a digest removes the image with its tags.
                    let tag_only = text(id, "imageDigest").is_none();
                    let r = match text(id, "imageTag") {
                        Some(t) if tag_only && i.tags.len() > 1 => {
                            self.images.delete_manifest(sb, &repo, t)
                        }
                        _ => self.images.delete_manifest(sb, &repo, &i.digest),
                    };
                    match r {
                        Ok(()) => {
                            let mut out = json!({"imageDigest": i.digest});
                            if let Some(t) = text(id, "imageTag") {
                                out["imageTag"] = json!(t);
                            }
                            deleted.push(out);
                        }
                        Err(e) => failures.push(image_failure(id, "ImageNotFound", &e.message())),
                    }
                }
                Ok(json!({"imageIds": deleted, "failures": failures}))
            }
            "PutImage" => {
                let repo = self.repo(ctx, b)?;
                let manifest =
                    text(b, "imageManifest").ok_or_else(|| invalid("imageManifest is required"))?;
                let digest = mcle_engine_registry::digest(manifest.as_bytes());
                if text(b, "imageDigest").is_some_and(|d| d != digest) {
                    return Err(err(
                        ErrorKind::InvalidArgument,
                        "ImageDigestDoesNotMatchException",
                        "The digest of the image manifest does not match the provided digest",
                    ));
                }
                let tag = text(b, "imageTag");
                if let Some(t) = tag {
                    if let Ok((d, _)) = self.images.manifest(sb, &repo, t) {
                        if d != digest && self.immutable(ctx, &repo) {
                            return Err(err(
                                ErrorKind::AlreadyExists,
                                "ImageTagAlreadyExistsException",
                                &format!("The image tag '{t}' already exists in the '{repo}' repository and cannot be overwritten because the repository is immutable."),
                            ));
                        }
                        if d == digest {
                            return Err(err(
                                ErrorKind::AlreadyExists,
                                "ImageAlreadyExistsException",
                                &format!("Image with digest '{digest}' and tag '{t}' already exists in the repository with name '{repo}' in registry with id '{registry}'"),
                            ));
                        }
                    }
                }
                let media = text(b, "imageManifestMediaType");
                let d = self
                    .images
                    .put_manifest(
                        sb,
                        &repo,
                        tag.unwrap_or(&digest),
                        media,
                        manifest.as_bytes().to_vec(),
                    )
                    .map_err(reg)?;
                let (_, m) = self.images.manifest(sb, &repo, &d).map_err(reg)?;
                let mut image_id = json!({"imageDigest": d});
                if let Some(t) = tag {
                    image_id["imageTag"] = json!(t);
                }
                Ok(json!({"image": {
                    "registryId": registry,
                    "repositoryName": repo,
                    "imageId": image_id,
                    "imageManifest": manifest,
                    "imageManifestMediaType": m.media_type,
                }}))
            }
            "PutImageTagMutability" | "PutImageScanningConfiguration" => {
                let repo = self.repo(ctx, b)?;
                let (field, value) = if op == "PutImageTagMutability" {
                    let v = text(b, "imageTagMutability").unwrap_or_default();
                    if !matches!(v, "MUTABLE" | "IMMUTABLE") {
                        return Err(invalid("MCLE supports MUTABLE and IMMUTABLE tags"));
                    }
                    ("imageTagMutability", json!(v))
                } else {
                    let v = b["imageScanningConfiguration"].clone();
                    if !v["scanOnPush"].is_boolean() {
                        return Err(invalid("imageScanningConfiguration.scanOnPush is required"));
                    }
                    ("imageScanningConfiguration", v)
                };
                let (account, region) = scope(ctx);
                let engine = self.generic.engine();
                let rec = engine
                    .get(sb, "repository", &format!("{account}/{region}/{repo}"))
                    .ok_or_else(|| invalid("repository not found"))?;
                let mut body = rec.body.clone();
                body[field] = value.clone();
                engine.replace(sb, rec, body)?;
                Ok(json!({"registryId": registry, "repositoryName": repo, field: value}))
            }
            "BatchCheckLayerAvailability" => {
                self.repo(ctx, b)?;
                let (mut layers, mut failures) = (Vec::new(), Vec::new());
                for d in b
                    .get("layerDigests")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let d = d.as_str().unwrap_or_default();
                    if !mcle_engine_registry::valid_digest(d) {
                        failures.push(json!({"layerDigest": d, "failureCode": "InvalidLayerDigest", "failureReason": "Invalid layer digest"}));
                        continue;
                    }
                    let mut l = json!({"layerDigest": d, "mediaType": "application/vnd.docker.image.rootfs.diff.tar.gzip"});
                    match self.images.blob_size(sb, d) {
                        Some(n) => {
                            l["layerAvailability"] = json!("AVAILABLE");
                            l["layerSize"] = json!(n);
                        }
                        None => l["layerAvailability"] = json!("UNAVAILABLE"),
                    }
                    layers.push(l);
                }
                Ok(json!({"layers": layers, "failures": failures}))
            }
            "InitiateLayerUpload" => {
                let repo = self.repo(ctx, b)?;
                let id = self.images.start_upload(sb, &repo).map_err(reg)?;
                Ok(json!({"uploadId": id, "partSize": PART}))
            }
            "UploadLayerPart" => {
                let repo = self.repo(ctx, b)?;
                let id = text(b, "uploadId").ok_or_else(|| invalid("uploadId is required"))?;
                let blob = text(b, "layerPartBlob").unwrap_or_default();
                let data = base64::engine::general_purpose::STANDARD
                    .decode(blob)
                    .map_err(|_| invalid("layerPartBlob is not base64"))?;
                let first = b.get("partFirstByte").and_then(Value::as_u64);
                let n = self
                    .images
                    .append_upload(sb, &repo, id, first, &data)
                    .map_err(|e| match e {
                        RegistryError::BlobUploadInvalid(m) => {
                            err(ErrorKind::InvalidArgument, "InvalidLayerPartException", &m)
                        }
                        e => upload(e),
                    })?;
                Ok(
                    json!({"registryId": registry, "repositoryName": repo, "uploadId": id, "lastByteReceived": n.saturating_sub(1)}),
                )
            }
            "CompleteLayerUpload" => {
                let repo = self.repo(ctx, b)?;
                let id = text(b, "uploadId").ok_or_else(|| invalid("uploadId is required"))?;
                let digest = b
                    .get("layerDigests")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                self.images
                    .finish_upload(sb, &repo, id, digest, &[])
                    .map_err(|e| match e {
                        RegistryError::DigestInvalid => err(
                            ErrorKind::InvalidArgument,
                            "InvalidLayerException",
                            "The layer digest calculation performed by Amazon ECR upon receipt of the image layer does not match the digest specified",
                        ),
                        e => upload(e),
                    })?;
                Ok(
                    json!({"registryId": registry, "repositoryName": repo, "uploadId": id, "layerDigest": digest}),
                )
            }
            "GetDownloadUrlForLayer" => {
                let repo = self.repo(ctx, b)?;
                let d = text(b, "layerDigest").unwrap_or_default();
                if self.images.blob(sb, d).is_none() {
                    return Err(err(
                        ErrorKind::NotFound,
                        "LayersNotFoundException",
                        &format!("The image layer {d} does not exist"),
                    ));
                }
                let base = mcle_engine_registry::endpoint()
                    .map(|e| format!("http://{e}"))
                    .unwrap_or_else(|| ctx.public_base_url.clone());
                let token = mcle_engine_registry::token(sb);
                Ok(
                    json!({"downloadUrl": format!("{base}/v2/{repo}/blobs/{d}?token={token}"), "layerDigest": d}),
                )
            }
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }

    /// Keeps the registry in step with repository records and points URIs at the local registry.
    fn decorate(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &Value,
        mut out: OpOutput,
    ) -> Result<OpOutput, CloudError> {
        let name = text(input, "repositoryName").map(str::to_string);
        match (op, &name) {
            ("CreateRepository", Some(n)) => {
                let _ = self.images.create_repository(&ctx.sandbox, n);
            }
            ("DeleteRepository", Some(n)) => {
                self.images.delete_repository(&ctx.sandbox, n);
            }
            _ => {}
        }
        if let mcle_sdk::io::Body::Json(v) = &mut out.body {
            let fix = |r: &mut Value| {
                if let Some(n) = r
                    .get("repositoryName")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                {
                    r["repositoryUri"] = json!(self.uri(ctx, &n));
                }
            };
            if let Some(r) = v.get_mut("repository") {
                fix(r);
            }
            if let Some(a) = v.get_mut("repositories").and_then(Value::as_array_mut) {
                a.iter_mut().for_each(fix);
            }
        }
        Ok(out)
    }

    fn precheck(&self, ctx: &RequestContext, op: &str, input: &Value) -> Result<(), CloudError> {
        if op != "DeleteRepository" || input.get("force").and_then(Value::as_bool) == Some(true) {
            return Ok(());
        }
        let Some(name) = text(input, "repositoryName") else {
            return Ok(());
        };
        if self
            .images
            .images(&ctx.sandbox, name)
            .is_ok_and(|i| !i.is_empty())
        {
            let (account, _) = scope(ctx);
            return Err(err(
                ErrorKind::Conflict,
                "RepositoryNotEmptyException",
                &format!("The repository with name '{name}' in registry with id '{account}' cannot be deleted because it still contains images"),
            ));
        }
        Ok(())
    }
}

fn reg(e: RegistryError) -> CloudError {
    match e {
        RegistryError::ManifestBlobUnknown(d) => err(
            ErrorKind::InvalidArgument,
            "LayersNotFoundException",
            &format!("Layers with digests '[{d}]' required for pushing image into repository are not found"),
        ),
        RegistryError::ManifestInvalid(m) => err(ErrorKind::InvalidArgument, "InvalidParameterException", &m),
        RegistryError::ManifestUnknown => err(ErrorKind::NotFound, "ImageNotFoundException", "Requested image not found"),
        e => invalid(&e.message()),
    }
}

fn upload(e: RegistryError) -> CloudError {
    match e {
        RegistryError::BlobUploadUnknown => err(
            ErrorKind::NotFound,
            "UploadNotFoundException",
            "The upload could not be found",
        ),
        e => invalid(&e.message()),
    }
}

/// ECR tokens are base64 `AWS:<password>`. The password is the caller's access key, so the
/// local registry can tell which sandbox a `docker login` belongs to.
fn token(key: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(format!("AWS:{key}"))
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Ecr {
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
        let body = input.body.clone();
        if meta.name == "DescribeRepositories" && !body["repositoryNames"].is_null() {
            self.precheck(ctx, meta.name, &body)?;
            return self.describe_named(ctx, meta, input).await;
        }
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if meta.crud.is_none() {
            if let Some(out) = self.registry_op(ctx, meta.name, &body)? {
                return Ok(OpOutput::json(out));
            }
            return Ok(OpOutput::json(self.images_op(ctx, meta.name, &body)?));
        }
        self.precheck(ctx, meta.name, &body)?;
        let policy_field = match meta.name {
            "PutLifecyclePolicy" | "GetLifecyclePolicy" | "DeleteLifecyclePolicy" => {
                Some("lifecyclePolicyText")
            }
            "SetRepositoryPolicy" | "GetRepositoryPolicy" | "DeleteRepositoryPolicy" => {
                Some("policyText")
            }
            _ => None,
        };
        if let Some(field) = policy_field {
            let prior = if meta.name.starts_with("Delete") {
                let get = meta.name.replacen("Delete", "Get", 1);
                match gen::OPS.iter().position(|m| m.name == get) {
                    Some(i) => {
                        let gm = &gen::OPS[i];
                        let gin = OpInput {
                            body: body.clone(),
                            ..input.clone()
                        };
                        Some(self.generic.serve_now(ctx, gm, gin)?)
                    }
                    None => None,
                }
            } else {
                None
            };
            let read = |o: &OpOutput| match &o.body {
                mcle_sdk::io::Body::Json(v) => v.get(field).cloned(),
                _ => None,
            };
            if let Some(p) = &prior {
                if read(p).is_none() {
                    let (code, what) = if field == "policyText" {
                        (
                            "RepositoryPolicyNotFoundException",
                            "Repository policy does not exist",
                        )
                    } else {
                        (
                            "LifecyclePolicyNotFoundException",
                            "Lifecycle policy does not exist",
                        )
                    };
                    return Err(err(ErrorKind::NotFound, code, what));
                }
            }
            let out = self.generic.serve_now(ctx, meta, input)?;
            let text = match meta.name {
                "PutLifecyclePolicy" | "SetRepositoryPolicy" => body.get(field).cloned(),
                n if n.starts_with("Delete") => prior.as_ref().and_then(read),
                _ => read(&out),
            };
            let (account, _) = scope(ctx);
            let mut v = json!({
                "registryId": body.get("registryId").cloned().unwrap_or(json!(account)),
                "repositoryName": body["repositoryName"],
            });
            if let Some(t) = text {
                v[field] = t;
            }
            if meta.name == "GetLifecyclePolicy" {
                v["lastEvaluatedAt"] = json!(0);
            }
            return Ok(OpOutput::json(v));
        }
        let out = self.generic.serve_now(ctx, meta, input)?;
        self.decorate(ctx, meta.name, &body, out)
    }
}
